//! Portable display identity reconciliation, parked assignments and generation-safe output leases.
//!
//! A host adapter enumerates the full active topology into a [`HostSnapshot`] after every native
//! display notification (hotplug, lid/clamshell change, mirror change, resume reprobe, or
//! display-manager/compositor recovery). [`reconcile_outputs`] is a pure function from the current
//! [`OutputState`] and that snapshot to a [`ReconcilePlan`]; [`OutputState::apply_plan`] then
//! retires dead leases, parks assignments and records pending attaches. Notification payloads are
//! never interpreted: the snapshot is the only topology input, so the cause recorded on it is
//! diagnostic only.
//!
//! # Identity
//!
//! Matching is local and best-effort, in this order:
//!
//! 1. a [`PlatformDisplayId`] (for example a locally hashed OS device-instance path) that is unique
//!    in the snapshot and among remembered displays;
//! 2. a [`HardwareFingerprint`] (a locally salted digest of EDID manufacturer/product/serial) that
//!    is unique in the snapshot and among remembered displays, which keeps assignments across a
//!    connector or dock rename;
//! 3. within one host epoch, the same native handle and connector name as an attached display.
//!
//! Missing or duplicated hardware identifiers never force a match. Every remaining observation
//! that could be a remembered display with an assignment or user label produces a
//! [`RemapRequest`]; those assignments stay parked until [`OutputState::resolve_remap`] records an
//! explicit user selection. Both identifier types are local-only: they have no serialization,
//! their `Debug` output is redacted, and no byte accessor exists, so they cannot become portable
//! assignment identity. User labels are private machine state for the same reason.
//!
//! # Leases and cancellation
//!
//! Every attach allocates a new, never-reused [`LeaseId`] and a fresh cancellation token. Retiring
//! a lease (disconnect, mirror target, native handle change or host-epoch change) cancels the
//! token, so preparation work observes cancellation, and [`OutputState::commit_present`] and
//! [`OutputState::accept_completion`] reject any [`SurfaceWorkTicket`] whose lease is no longer the
//! display's current lease. An old completion therefore cannot target a replacement lease.
//!
//! # Parking and grace
//!
//! A parked assignment keeps its output resources for at most the configured bounded grace. After
//! [`OutputState::expire_parked`] releases them, the assignment and its settings remain parked.
//! Reconnect requires [`OutputState::attach`] with freshly probed scale, backend and package
//! availability; only a valid assignment is restored, and the caller must rebuild capabilities and
//! transforms for the returned topology generation.
//!
//! This module performs no native calls. It is single-owner state; hosts post native callbacks to
//! the owning runtime thread and must not call into it from a native callback.

use std::{sync::Arc, time::Duration};

use ascii_core::{
    AssignmentId, CancellationToken, Generation, ID_BYTES, MonitorFallbackMatch, MonitorId,
    coordinates::OutputScale,
};

/// Maximum outputs accepted in one host snapshot.
pub const MAX_SNAPSHOT_OUTPUTS: usize = 32;
/// Maximum remembered displays (attached, available, parked or awaiting remap).
pub const MAX_KNOWN_DISPLAYS: usize = 64;
/// Upper bound for the configured parked-resource grace.
pub const MAX_PARK_GRACE: Duration = Duration::from_secs(10 * 60);
/// Maximum UTF-8 bytes in a connector name or user label.
pub const MAX_DISPLAY_TEXT_BYTES: usize = 64;

/// Output reconciliation failures with explicit categories.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputError {
    /// The snapshot is malformed; no state changed.
    InvalidSnapshot(SnapshotDefect),
    /// The snapshot or plan is older than, or was computed against a different state than, the
    /// current state.
    StaleGeneration,
    /// The referenced display or native output is unknown to the current state.
    UnknownDisplay,
    /// The operation is not valid in the display's current state.
    InvalidState,
    /// The lease was retired or replaced; the work must not present.
    RetiredLease,
    /// Cancellation took effect before the guarded commit.
    Cancelled,
    /// The host reports the rendering backend is unavailable for this output.
    BackendUnavailable,
    /// The assigned package is unavailable; the assignment stays parked.
    PackageUnavailable,
    /// A bounded table is full or a counter is exhausted.
    CapacityExceeded,
    /// The policy value is outside its documented bounds.
    InvalidPolicy,
    /// A connector name or label is empty, too long or contains control characters.
    InvalidText,
}

impl core::fmt::Display for OutputError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let text = match self {
            Self::InvalidSnapshot(_) => "invalid host display snapshot",
            Self::StaleGeneration => "stale display topology generation",
            Self::UnknownDisplay => "unknown display",
            Self::InvalidState => "invalid display state transition",
            Self::RetiredLease => "output lease is retired",
            Self::Cancelled => "output work was cancelled",
            Self::BackendUnavailable => "output backend is unavailable",
            Self::PackageUnavailable => "assigned package is unavailable",
            Self::CapacityExceeded => "display capacity exceeded",
            Self::InvalidPolicy => "invalid output policy",
            Self::InvalidText => "invalid display text",
        };
        formatter.write_str(text)
    }
}

impl core::error::Error for OutputError {}

/// Reasons a [`HostSnapshot`] is rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotDefect {
    /// More than [`MAX_SNAPSHOT_OUTPUTS`] outputs.
    TooManyOutputs,
    /// Two observations share a native handle.
    DuplicateNativeHandle,
    /// A mirror target names a source that is absent or itself a mirror target.
    InvalidMirrorSource,
}

macro_rules! local_digest {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Eq, Hash, PartialEq)]
        pub struct $name([u8; 32]);

        impl $name {
            /// Wraps a local digest; the all-zero value is rejected as a missing identifier.
            #[must_use]
            pub fn from_local_digest(digest: [u8; 32]) -> Option<Self> {
                (digest != [0; 32]).then_some(Self(digest))
            }
        }

        impl core::fmt::Debug for $name {
            fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                formatter.write_str(concat!(stringify!($name), "(<local>)"))
            }
        }
    };
}

local_digest!(
    /// Local digest of an OS-persisted platform display identifier (for example a hashed device
    /// instance path). Local machine state only: never serialized, exported or logged.
    PlatformDisplayId
);
local_digest!(
    /// Local, salted digest of EDID manufacturer/product/serial. Hardware identifiers can be
    /// missing or duplicated, so this is never portable identity: never serialized, exported or
    /// logged.
    HardwareFingerprint
);

fn validate_text(text: &str) -> Result<(), OutputError> {
    if text.is_empty()
        || text.len() > MAX_DISPLAY_TEXT_BYTES
        || text.chars().any(char::is_control)
        || text.trim().is_empty()
    {
        Err(OutputError::InvalidText)
    } else {
        Ok(())
    }
}

/// Native connector name (for example `DISPLAY2` or `DP-1`). A hint only: docks and drivers may
/// rename connectors, so a new name never discards settings on its own.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ConnectorName(String);

impl ConnectorName {
    /// Creates a bounded printable connector name.
    pub fn new(name: &str) -> Result<Self, OutputError> {
        validate_text(name)?;
        Ok(Self(name.to_owned()))
    }

    /// Returns the connector name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A user-chosen display label remembered locally for remapping. Private machine state; its
/// `Debug` output is redacted.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct UserLabel(String);

impl UserLabel {
    /// Creates a bounded printable label.
    pub fn new(label: &str) -> Result<Self, OutputError> {
        validate_text(label)?;
        Ok(Self(label.to_owned()))
    }

    /// Returns the label for local UI display.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl core::fmt::Debug for UserLabel {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("UserLabel(<local>)")
    }
}

/// Opaque native output handle valid only within one host epoch (for example an `HMONITOR`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NativeOutputHandle(u64);

impl NativeOutputHandle {
    /// Wraps a host-epoch-scoped handle value.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

/// A never-reused presentation lease for one attached display.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LeaseId(u64);

impl LeaseId {
    /// Returns the lease counter value.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// How an output participates in the current topology.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputRole {
    /// An independently presentable output (including a mirror source).
    Independent,
    /// A clone of `source`; it is not an independent surface and its assignment parks.
    MirrorTarget {
        /// The presenting source output.
        source: NativeOutputHandle,
    },
}

/// One output from a full native enumeration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputObservation {
    native: NativeOutputHandle,
    platform_id: Option<PlatformDisplayId>,
    hardware: Option<HardwareFingerprint>,
    connector: Option<ConnectorName>,
    fallback: MonitorFallbackMatch,
    role: OutputRole,
}

impl OutputObservation {
    /// Creates an observation with no platform or hardware identifiers.
    #[must_use]
    pub const fn new(native: NativeOutputHandle, fallback: MonitorFallbackMatch) -> Self {
        Self {
            native,
            platform_id: None,
            hardware: None,
            connector: None,
            fallback,
            role: OutputRole::Independent,
        }
    }

    /// Adds a local platform identifier.
    #[must_use]
    pub const fn with_platform_id(mut self, id: PlatformDisplayId) -> Self {
        self.platform_id = Some(id);
        self
    }

    /// Adds a local hardware fingerprint.
    #[must_use]
    pub const fn with_hardware(mut self, hardware: HardwareFingerprint) -> Self {
        self.hardware = Some(hardware);
        self
    }

    /// Adds the native connector name.
    #[must_use]
    pub fn with_connector(mut self, connector: ConnectorName) -> Self {
        self.connector = Some(connector);
        self
    }

    /// Marks this output as a clone of `source`.
    #[must_use]
    pub const fn mirroring(mut self, source: NativeOutputHandle) -> Self {
        self.role = OutputRole::MirrorTarget { source };
        self
    }

    /// Returns the native handle.
    #[must_use]
    pub const fn native(&self) -> NativeOutputHandle {
        self.native
    }

    /// Returns the connector name, if reported.
    #[must_use]
    pub const fn connector(&self) -> Option<&ConnectorName> {
        self.connector.as_ref()
    }

    /// Returns the best-effort desktop geometry.
    #[must_use]
    pub const fn fallback(&self) -> MonitorFallbackMatch {
        self.fallback
    }

    /// Returns the output role.
    #[must_use]
    pub const fn role(&self) -> OutputRole {
        self.role
    }
}

/// Diagnostic cause of a re-enumeration. Reconciliation never branches on it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TopologyCause {
    /// A display was connected or disconnected.
    Hotplug,
    /// A laptop lid or clamshell state changed.
    LidOrClamshell,
    /// Mirroring was enabled or disabled.
    MirrorChange,
    /// The display manager or compositor restarted.
    CompositorRecovery,
    /// The host re-probed after resume or session unlock.
    ResumeReprobe,
    /// Startup or an unspecified notification.
    Unknown,
}

/// A complete, validated enumeration of the active display topology.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostSnapshot {
    generation: Generation,
    host_epoch: u64,
    cause: TopologyCause,
    outputs: Vec<OutputObservation>,
}

impl HostSnapshot {
    /// Validates a full enumeration. `host_epoch` changes whenever native handles become invalid
    /// (display-manager or compositor recovery, host restart).
    pub fn new(
        generation: Generation,
        host_epoch: u64,
        cause: TopologyCause,
        outputs: Vec<OutputObservation>,
    ) -> Result<Self, OutputError> {
        if outputs.len() > MAX_SNAPSHOT_OUTPUTS {
            return Err(OutputError::InvalidSnapshot(SnapshotDefect::TooManyOutputs));
        }
        for (index, output) in outputs.iter().enumerate() {
            if outputs[..index]
                .iter()
                .any(|other| other.native == output.native)
            {
                return Err(OutputError::InvalidSnapshot(
                    SnapshotDefect::DuplicateNativeHandle,
                ));
            }
            if let OutputRole::MirrorTarget { source } = output.role {
                let valid = outputs.iter().any(|candidate| {
                    candidate.native == source
                        && candidate.native != output.native
                        && candidate.role == OutputRole::Independent
                });
                if !valid {
                    return Err(OutputError::InvalidSnapshot(
                        SnapshotDefect::InvalidMirrorSource,
                    ));
                }
            }
        }
        Ok(Self {
            generation,
            host_epoch,
            cause,
            outputs,
        })
    }

    /// Returns the topology generation.
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.generation
    }

    /// Returns the diagnostic cause.
    #[must_use]
    pub const fn cause(&self) -> TopologyCause {
        self.cause
    }

    /// Returns the observations.
    #[must_use]
    pub fn outputs(&self) -> &[OutputObservation] {
        &self.outputs
    }

    fn observation(&self, native: NativeOutputHandle) -> Option<&OutputObservation> {
        self.outputs.iter().find(|output| output.native == native)
    }
}

/// Bounded output lifecycle policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutputPolicy {
    park_grace: Duration,
}

impl OutputPolicy {
    /// Creates a policy; the grace must be at most [`MAX_PARK_GRACE`].
    pub fn new(park_grace: Duration) -> Result<Self, OutputError> {
        if park_grace > MAX_PARK_GRACE {
            return Err(OutputError::InvalidPolicy);
        }
        Ok(Self { park_grace })
    }

    /// Returns how long a parked assignment may hold output resources.
    #[must_use]
    pub const fn park_grace(self) -> Duration {
        self.park_grace
    }
}

impl Default for OutputPolicy {
    fn default() -> Self {
        Self {
            park_grace: Duration::from_secs(30),
        }
    }
}

/// Why an assignment is parked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParkReason {
    /// The display is absent from the current enumeration (including a closed lid).
    Disconnected,
    /// The display is a mirror target and has no independent surface.
    MirrorTarget,
    /// Identity is ambiguous; waiting for an explicit user remap.
    AwaitingRemap,
    /// Matched and present, waiting for a refreshed attach.
    PendingAttach,
    /// The refreshed probe reported no usable backend.
    BackendUnavailable,
    /// The assigned package was unavailable at reconnect.
    PackageUnavailable,
}

/// Public per-display presentation status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayStatus {
    /// Attached under `lease`.
    Attached {
        /// The current lease.
        lease: LeaseId,
    },
    /// Present without an assignment.
    Available,
    /// Not presenting.
    Parked {
        /// Why the display is parked.
        reason: ParkReason,
        /// Whether output resources are still held within the grace period.
        resources_held: bool,
    },
}

#[derive(Debug)]
enum Presence {
    Attached {
        native: NativeOutputHandle,
        lease: LeaseId,
        token: Arc<CancellationToken>,
    },
    Available {
        native: NativeOutputHandle,
    },
    Pending {
        native: NativeOutputHandle,
    },
    Parked {
        since: Duration,
        reason: ParkReason,
        resources_held: bool,
    },
}

#[derive(Debug)]
struct KnownDisplay {
    id: MonitorId,
    platform_id: Option<PlatformDisplayId>,
    hardware: Option<HardwareFingerprint>,
    connector: Option<ConnectorName>,
    fallback: MonitorFallbackMatch,
    label: Option<UserLabel>,
    assignment: Option<AssignmentId>,
    presence: Presence,
}

impl KnownDisplay {
    fn has_user_state(&self) -> bool {
        self.assignment.is_some() || self.label.is_some()
    }

    fn attached_native(&self) -> Option<(NativeOutputHandle, LeaseId)> {
        match self.presence {
            Presence::Attached { native, lease, .. } => Some((native, lease)),
            _ => None,
        }
    }

    fn native(&self) -> Option<NativeOutputHandle> {
        match self.presence {
            Presence::Attached { native, .. }
            | Presence::Available { native }
            | Presence::Pending { native } => Some(native),
            Presence::Parked { .. } => None,
        }
    }

    fn learn(&mut self, observation: &OutputObservation) {
        if observation.platform_id.is_some() {
            self.platform_id = observation.platform_id;
        }
        if observation.hardware.is_some() {
            self.hardware = observation.hardware;
        }
        if observation.connector.is_some() {
            self.connector.clone_from(&observation.connector);
        }
        self.fallback = observation.fallback;
    }
}

/// One remembered display offered to the user as a remap candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemapCandidate {
    /// Local display ID.
    pub display: MonitorId,
    /// Remembered user label, if any.
    pub label: Option<UserLabel>,
    /// Parked assignment, if any.
    pub assignment: Option<AssignmentId>,
    /// Last known connector name.
    pub connector: Option<ConnectorName>,
}

/// Ambiguous observations and the parked displays they could be.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemapRequest {
    /// Native outputs that are not attached until the user chooses.
    pub outputs: Vec<NativeOutputHandle>,
    /// Remembered displays that remain parked until the user chooses.
    pub candidates: Vec<RemapCandidate>,
}

/// One step of a reconcile plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OutputAction {
    /// The attached lease remains valid.
    Keep {
        /// Display.
        display: MonitorId,
        /// Unchanged lease.
        lease: LeaseId,
    },
    /// Cancel the lease's surface work; it can never present again.
    Retire {
        /// Display.
        display: MonitorId,
        /// Retired lease.
        lease: LeaseId,
    },
    /// Park the display's assignment.
    Park {
        /// Display.
        display: MonitorId,
        /// Reason.
        reason: ParkReason,
    },
    /// Present again: re-probe scale, backend and package availability, then call
    /// [`OutputState::attach`].
    Attach {
        /// Display.
        display: MonitorId,
        /// Native output it now occupies.
        native: NativeOutputHandle,
    },
    /// Matched display with no assignment.
    Available {
        /// Display.
        display: MonitorId,
        /// Native output.
        native: NativeOutputHandle,
    },
    /// An unknown display to remember without an assignment.
    Discover {
        /// Native output.
        native: NativeOutputHandle,
    },
    /// A disconnected display without assignment or label is forgotten.
    Forget {
        /// Display.
        display: MonitorId,
    },
    /// Ambiguous identity; ask the user.
    RequestRemap(RemapRequest),
}

/// Whether a plan changes state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanDisposition {
    /// Apply the actions.
    Apply,
    /// The snapshot generation was already applied; nothing to do (duplicate notification).
    Duplicate,
    /// The snapshot is older than the applied state and is ignored.
    Stale,
}

/// The result of [`reconcile_outputs`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReconcilePlan {
    base_generation: Option<Generation>,
    snapshot_generation: Generation,
    disposition: PlanDisposition,
    actions: Vec<OutputAction>,
}

impl ReconcilePlan {
    /// Returns whether the plan changes state.
    #[must_use]
    pub const fn disposition(&self) -> PlanDisposition {
        self.disposition
    }

    /// Returns the ordered actions (retirements first).
    #[must_use]
    pub fn actions(&self) -> &[OutputAction] {
        &self.actions
    }

    /// Returns the pending remap request, if any.
    #[must_use]
    pub fn remap_request(&self) -> Option<&RemapRequest> {
        self.actions.iter().find_map(|action| match action {
            OutputAction::RequestRemap(request) => Some(request),
            _ => None,
        })
    }

    /// Returns the leases this plan retires.
    #[must_use]
    pub fn retired_leases(&self) -> Vec<LeaseId> {
        self.actions
            .iter()
            .filter_map(|action| match action {
                OutputAction::Retire { lease, .. } => Some(*lease),
                _ => None,
            })
            .collect()
    }
}

/// Captured authority to prepare and present on one lease.
#[derive(Clone, Debug)]
pub struct SurfaceWorkTicket {
    display: MonitorId,
    lease: LeaseId,
    generation: Generation,
    token: Arc<CancellationToken>,
}

impl SurfaceWorkTicket {
    /// Returns the display.
    #[must_use]
    pub const fn display(&self) -> MonitorId {
        self.display
    }

    /// Returns the captured lease.
    #[must_use]
    pub const fn lease(&self) -> LeaseId {
        self.lease
    }

    /// Returns the topology generation captured with the ticket.
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.generation
    }

    /// Returns whether the lease's work was cancelled; preparation should stop promptly.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }
}

/// Freshly probed host facts required before attaching.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttachRefresh {
    /// Current output scale.
    pub scale: OutputScale,
    /// Whether a rendering backend is usable on this output now.
    pub backend_available: bool,
    /// Whether the assigned package is installed and valid now.
    pub package_available: bool,
}

/// A successful attach; capabilities and transforms must be rebuilt for `generation`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attached {
    /// The new lease.
    pub lease: LeaseId,
    /// Restored assignment.
    pub assignment: AssignmentId,
    /// Topology generation for the rebuilt transforms.
    pub generation: Generation,
    /// Refreshed scale for the rebuilt transforms.
    pub scale: OutputScale,
}

/// Output resources released after the parked grace expired.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReleasedOutput {
    /// Display.
    pub display: MonitorId,
    /// The assignment that stays parked.
    pub assignment: Option<AssignmentId>,
}

/// The user's answer to a [`RemapRequest`] for one native output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemapChoice {
    /// The output is this remembered display.
    Existing(MonitorId),
    /// The output is a new display.
    NewDisplay,
}

#[derive(Debug)]
struct PendingRemap {
    generation: Generation,
    observations: Vec<OutputObservation>,
    displays: Vec<MonitorId>,
}

/// Single-owner local output state.
#[derive(Debug)]
pub struct OutputState {
    policy: OutputPolicy,
    generation: Option<Generation>,
    host_epoch: Option<u64>,
    displays: Vec<KnownDisplay>,
    pending_remap: Option<PendingRemap>,
    next_lease: u64,
    next_display: u64,
}

impl Default for OutputState {
    fn default() -> Self {
        Self::new(OutputPolicy::default())
    }
}

/// Computes the plan for `new` against `old` without changing either.
#[must_use]
pub fn reconcile_outputs(old: &OutputState, new: &HostSnapshot) -> ReconcilePlan {
    let mut plan = ReconcilePlan {
        base_generation: old.generation,
        snapshot_generation: new.generation,
        disposition: PlanDisposition::Apply,
        actions: Vec::new(),
    };
    if let Some(current) = old.generation {
        if new.generation < current {
            plan.disposition = PlanDisposition::Stale;
            return plan;
        }
        if new.generation == current {
            plan.disposition = PlanDisposition::Duplicate;
            return plan;
        }
    }
    let epoch_changed = old.host_epoch.is_some_and(|epoch| epoch != new.host_epoch);
    let mut matched: Vec<Option<usize>> = vec![None; new.outputs.len()];
    let mut taken = vec![false; old.displays.len()];

    let bind = |matched: &mut [Option<usize>], taken: &mut [bool], obs: usize, known: usize| {
        matched[obs] = Some(known);
        taken[known] = true;
    };

    // Tier 1: unique local platform identifier.
    for (obs_index, observation) in new.outputs.iter().enumerate() {
        let Some(id) = observation.platform_id else {
            continue;
        };
        if count(new.outputs.iter().map(|o| o.platform_id), id) != 1 {
            continue;
        }
        if let Some(known) = unique_known(old, |display| display.platform_id == Some(id))
            && !taken[known]
        {
            bind(&mut matched, &mut taken, obs_index, known);
        }
    }
    // Tier 2: unique hardware fingerprint on both sides (connector/dock rename).
    for (obs_index, observation) in new.outputs.iter().enumerate() {
        if matched[obs_index].is_some() {
            continue;
        }
        let Some(hardware) = observation.hardware else {
            continue;
        };
        if count(new.outputs.iter().map(|o| o.hardware), hardware) != 1 {
            continue;
        }
        if let Some(known) = unique_known(old, |display| display.hardware == Some(hardware))
            && !taken[known]
        {
            bind(&mut matched, &mut taken, obs_index, known);
        }
    }
    // Tier 3: same native handle and connector within one host epoch.
    if !epoch_changed {
        for (obs_index, observation) in new.outputs.iter().enumerate() {
            if matched[obs_index].is_some() || observation.connector.is_none() {
                continue;
            }
            let candidate = old
                .displays
                .iter()
                .enumerate()
                .position(|(index, display)| {
                    !taken[index]
                        && display.native() == Some(observation.native)
                        && display.connector == observation.connector
                        && !hardware_conflicts(display.hardware, observation.hardware)
                });
            if let Some(known) = candidate {
                bind(&mut matched, &mut taken, obs_index, known);
            }
        }
    }

    // Ambiguity: an unmatched observation that could be an unmatched display with user state.
    let mut remap_outputs = Vec::new();
    let mut remap_displays: Vec<usize> = Vec::new();
    for (obs_index, observation) in new.outputs.iter().enumerate() {
        if matched[obs_index].is_some() {
            continue;
        }
        let candidates: Vec<usize> = old
            .displays
            .iter()
            .enumerate()
            .filter(|(index, display)| {
                !taken[*index]
                    && display.has_user_state()
                    && !hardware_conflicts(display.hardware, observation.hardware)
            })
            .map(|(index, _)| index)
            .collect();
        if candidates.is_empty() {
            continue;
        }
        remap_outputs.push(observation.native);
        for candidate in candidates {
            if !remap_displays.contains(&candidate) {
                remap_displays.push(candidate);
            }
        }
    }

    // Retirements first, so no surface work outlives a dead native output.
    let mut later = Vec::new();
    for (index, display) in old.displays.iter().enumerate() {
        let observation = new
            .outputs
            .iter()
            .zip(&matched)
            .find(|(_, known)| **known == Some(index))
            .map(|(observation, _)| observation);
        let attached = display.attached_native();
        match observation {
            Some(observation) => {
                let mirror = matches!(observation.role, OutputRole::MirrorTarget { .. });
                if let Some((native, lease)) = attached {
                    if !mirror && !epoch_changed && native == observation.native {
                        later.push(OutputAction::Keep {
                            display: display.id,
                            lease,
                        });
                        continue;
                    }
                    plan.actions.push(OutputAction::Retire {
                        display: display.id,
                        lease,
                    });
                }
                if mirror {
                    later.push(OutputAction::Park {
                        display: display.id,
                        reason: ParkReason::MirrorTarget,
                    });
                } else if display.assignment.is_some() {
                    later.push(OutputAction::Attach {
                        display: display.id,
                        native: observation.native,
                    });
                } else {
                    later.push(OutputAction::Available {
                        display: display.id,
                        native: observation.native,
                    });
                }
            }
            None => {
                if let Some((_, lease)) = attached {
                    plan.actions.push(OutputAction::Retire {
                        display: display.id,
                        lease,
                    });
                }
                if remap_displays.contains(&index) {
                    later.push(OutputAction::Park {
                        display: display.id,
                        reason: ParkReason::AwaitingRemap,
                    });
                } else if display.has_user_state() {
                    let already = matches!(
                        display.presence,
                        Presence::Parked {
                            reason: ParkReason::Disconnected,
                            ..
                        }
                    );
                    if !already {
                        later.push(OutputAction::Park {
                            display: display.id,
                            reason: ParkReason::Disconnected,
                        });
                    }
                } else {
                    later.push(OutputAction::Forget {
                        display: display.id,
                    });
                }
            }
        }
    }
    plan.actions.extend(later);
    for (obs_index, observation) in new.outputs.iter().enumerate() {
        if matched[obs_index].is_none() && !remap_outputs.contains(&observation.native) {
            plan.actions.push(OutputAction::Discover {
                native: observation.native,
            });
        }
    }
    if !remap_outputs.is_empty() {
        let candidates = remap_displays
            .iter()
            .map(|&index| {
                let display = &old.displays[index];
                RemapCandidate {
                    display: display.id,
                    label: display.label.clone(),
                    assignment: display.assignment,
                    connector: display.connector.clone(),
                }
            })
            .collect();
        plan.actions.push(OutputAction::RequestRemap(RemapRequest {
            outputs: remap_outputs,
            candidates,
        }));
    }
    plan
}

fn count<T: PartialEq + Copy>(values: impl Iterator<Item = Option<T>>, wanted: T) -> usize {
    values.filter(|value| *value == Some(wanted)).count()
}

fn unique_known(state: &OutputState, predicate: impl Fn(&KnownDisplay) -> bool) -> Option<usize> {
    let mut found = None;
    for (index, display) in state.displays.iter().enumerate() {
        if predicate(display) {
            if found.is_some() {
                return None;
            }
            found = Some(index);
        }
    }
    found
}

fn hardware_conflicts(
    known: Option<HardwareFingerprint>,
    observed: Option<HardwareFingerprint>,
) -> bool {
    matches!((known, observed), (Some(left), Some(right)) if left != right)
}

impl OutputState {
    /// Creates empty state with a bounded policy.
    #[must_use]
    pub const fn new(policy: OutputPolicy) -> Self {
        Self {
            policy,
            generation: None,
            host_epoch: None,
            displays: Vec::new(),
            pending_remap: None,
            next_lease: 1,
            next_display: 1,
        }
    }

    /// Returns the last applied topology generation.
    #[must_use]
    pub const fn generation(&self) -> Option<Generation> {
        self.generation
    }

    /// Returns remembered display IDs in a stable order.
    #[must_use]
    pub fn displays(&self) -> Vec<MonitorId> {
        self.displays.iter().map(|display| display.id).collect()
    }

    /// Returns the display occupying `native` in the applied snapshot.
    #[must_use]
    pub fn display_for_native(&self, native: NativeOutputHandle) -> Option<MonitorId> {
        self.displays
            .iter()
            .find(|display| display.native() == Some(native))
            .map(|display| display.id)
    }

    /// Returns a display's status.
    #[must_use]
    pub fn status(&self, display: MonitorId) -> Option<DisplayStatus> {
        let display = self.find(display)?;
        Some(match &display.presence {
            Presence::Attached { lease, .. } => DisplayStatus::Attached { lease: *lease },
            Presence::Available { .. } => DisplayStatus::Available,
            Presence::Pending { .. } => DisplayStatus::Parked {
                reason: ParkReason::PendingAttach,
                resources_held: false,
            },
            Presence::Parked {
                reason,
                resources_held,
                ..
            } => DisplayStatus::Parked {
                reason: *reason,
                resources_held: *resources_held,
            },
        })
    }

    /// Returns a display's assignment, attached or parked.
    #[must_use]
    pub fn assignment(&self, display: MonitorId) -> Option<AssignmentId> {
        self.find(display)?.assignment
    }

    /// Returns a display's remembered label for local UI.
    #[must_use]
    pub fn label(&self, display: MonitorId) -> Option<&UserLabel> {
        self.find(display)?.label.as_ref()
    }

    /// Returns the number of displays holding output resources (attached or parked within grace).
    #[must_use]
    pub fn held_resource_count(&self) -> usize {
        self.displays
            .iter()
            .filter(|display| match display.presence {
                Presence::Attached { .. } => true,
                Presence::Parked { resources_held, .. } => resources_held,
                Presence::Available { .. } | Presence::Pending { .. } => false,
            })
            .count()
    }

    /// Returns the unresolved remap request, if any.
    #[must_use]
    pub fn pending_remap(&self) -> Option<RemapRequest> {
        let pending = self.pending_remap.as_ref()?;
        Some(RemapRequest {
            outputs: pending
                .observations
                .iter()
                .map(OutputObservation::native)
                .collect(),
            candidates: pending
                .displays
                .iter()
                .filter_map(|id| self.find(*id))
                .map(|display| RemapCandidate {
                    display: display.id,
                    label: display.label.clone(),
                    assignment: display.assignment,
                    connector: display.connector.clone(),
                })
                .collect(),
        })
    }

    /// Applies a plan computed by [`reconcile_outputs`] for `snapshot` against this exact state.
    ///
    /// Retired leases have their tokens cancelled before anything else changes. Returns the
    /// displays discovered by this plan.
    pub fn apply_plan(
        &mut self,
        snapshot: &HostSnapshot,
        plan: &ReconcilePlan,
        now: Duration,
    ) -> Result<Vec<MonitorId>, OutputError> {
        match plan.disposition {
            PlanDisposition::Duplicate => return Ok(Vec::new()),
            PlanDisposition::Stale => return Err(OutputError::StaleGeneration),
            PlanDisposition::Apply => {}
        }
        if plan.base_generation != self.generation
            || plan.snapshot_generation != snapshot.generation
        {
            return Err(OutputError::StaleGeneration);
        }
        let discoveries = plan
            .actions
            .iter()
            .filter(|action| matches!(action, OutputAction::Discover { .. }))
            .count();
        let forgets = plan
            .actions
            .iter()
            .filter(|action| matches!(action, OutputAction::Forget { .. }))
            .count();
        if self.displays.len() + discoveries - forgets.min(self.displays.len()) > MAX_KNOWN_DISPLAYS
        {
            return Err(OutputError::CapacityExceeded);
        }
        self.next_display
            .checked_add(discoveries as u64)
            .ok_or(OutputError::CapacityExceeded)?;
        let first_display = self.next_display;

        for action in &plan.actions {
            if let OutputAction::Retire { display, lease } = action {
                let known = self.find_mut(*display).ok_or(OutputError::UnknownDisplay)?;
                if let Presence::Attached {
                    lease: current,
                    token,
                    ..
                } = &known.presence
                    && current == lease
                {
                    token.cancel();
                }
                known.presence = Presence::Parked {
                    since: now,
                    reason: ParkReason::Disconnected,
                    resources_held: true,
                };
            }
        }
        let mut discovered = Vec::new();
        for action in &plan.actions {
            match action {
                OutputAction::Retire { .. } | OutputAction::Keep { .. } => {}
                OutputAction::Park { display, reason } => {
                    let known = self.find_mut(*display).ok_or(OutputError::UnknownDisplay)?;
                    let (since, held) = match known.presence {
                        Presence::Parked {
                            since,
                            resources_held,
                            ..
                        } => (since, resources_held),
                        _ => (now, false),
                    };
                    known.presence = Presence::Parked {
                        since,
                        reason: *reason,
                        resources_held: held,
                    };
                }
                OutputAction::Attach { display, native }
                | OutputAction::Available { display, native } => {
                    let observation = snapshot
                        .observation(*native)
                        .ok_or(OutputError::UnknownDisplay)?
                        .clone();
                    let known = self.find_mut(*display).ok_or(OutputError::UnknownDisplay)?;
                    known.learn(&observation);
                    known.presence = if matches!(action, OutputAction::Attach { .. }) {
                        Presence::Pending { native: *native }
                    } else {
                        Presence::Available { native: *native }
                    };
                }
                OutputAction::Discover { native } => {
                    let observation = snapshot
                        .observation(*native)
                        .ok_or(OutputError::UnknownDisplay)?;
                    let id = local_display_id(first_display + discovered.len() as u64)?;
                    self.displays.push(KnownDisplay {
                        id,
                        platform_id: observation.platform_id,
                        hardware: observation.hardware,
                        connector: observation.connector.clone(),
                        fallback: observation.fallback,
                        label: None,
                        assignment: None,
                        presence: if matches!(observation.role, OutputRole::MirrorTarget { .. }) {
                            Presence::Parked {
                                since: now,
                                reason: ParkReason::MirrorTarget,
                                resources_held: false,
                            }
                        } else {
                            Presence::Available { native: *native }
                        },
                    });
                    discovered.push(id);
                }
                OutputAction::Forget { display } => {
                    self.displays.retain(|known| known.id != *display);
                }
                OutputAction::RequestRemap(_) => {}
            }
        }
        self.next_display = first_display + discovered.len() as u64;
        self.pending_remap = plan.remap_request().map(|request| PendingRemap {
            generation: snapshot.generation,
            observations: request
                .outputs
                .iter()
                .filter_map(|native| snapshot.observation(*native).cloned())
                .collect(),
            displays: request
                .candidates
                .iter()
                .map(|candidate| candidate.display)
                .collect(),
        });
        self.generation = Some(snapshot.generation);
        self.host_epoch = Some(snapshot.host_epoch);
        Ok(discovered)
    }

    /// Attaches a matched display after re-probing the host. Only a valid assignment is restored;
    /// otherwise the assignment stays parked with the refreshed reason.
    pub fn attach(
        &mut self,
        display: MonitorId,
        refresh: AttachRefresh,
        now: Duration,
    ) -> Result<Attached, OutputError> {
        let generation = self.generation.ok_or(OutputError::InvalidState)?;
        let lease_value = self.next_lease;
        let known = self.find_mut(display).ok_or(OutputError::UnknownDisplay)?;
        let Presence::Pending { native } = known.presence else {
            return Err(OutputError::InvalidState);
        };
        let assignment = known.assignment.ok_or(OutputError::InvalidState)?;
        if !refresh.backend_available || !refresh.package_available {
            known.presence = Presence::Parked {
                since: now,
                reason: if refresh.backend_available {
                    ParkReason::PackageUnavailable
                } else {
                    ParkReason::BackendUnavailable
                },
                resources_held: false,
            };
            return Err(if refresh.backend_available {
                OutputError::PackageUnavailable
            } else {
                OutputError::BackendUnavailable
            });
        }
        let next = lease_value
            .checked_add(1)
            .ok_or(OutputError::CapacityExceeded)?;
        let lease = LeaseId(lease_value);
        known.presence = Presence::Attached {
            native,
            lease,
            token: Arc::new(CancellationToken::new()),
        };
        self.next_lease = next;
        Ok(Attached {
            lease,
            assignment,
            generation,
            scale: refresh.scale,
        })
    }

    /// Records the assignment for a display. A present display becomes pending attach.
    pub fn assign(
        &mut self,
        display: MonitorId,
        assignment: Option<AssignmentId>,
    ) -> Result<Option<LeaseId>, OutputError> {
        let known = self.find_mut(display).ok_or(OutputError::UnknownDisplay)?;
        known.assignment = assignment;
        let mut retired = None;
        match &known.presence {
            Presence::Attached {
                native,
                lease,
                token,
            } => {
                token.cancel();
                retired = Some(*lease);
                known.presence = if assignment.is_some() {
                    Presence::Pending { native: *native }
                } else {
                    Presence::Available { native: *native }
                };
            }
            Presence::Available { native } | Presence::Pending { native } => {
                let native = *native;
                known.presence = if assignment.is_some() {
                    Presence::Pending { native }
                } else {
                    Presence::Available { native }
                };
            }
            Presence::Parked { .. } => {}
        }
        Ok(retired)
    }

    /// Remembers or clears a private local label.
    pub fn set_label(
        &mut self,
        display: MonitorId,
        label: Option<UserLabel>,
    ) -> Result<(), OutputError> {
        self.find_mut(display)
            .ok_or(OutputError::UnknownDisplay)?
            .label = label;
        Ok(())
    }

    /// Resolves one ambiguous output with an explicit user choice. The chosen display learns the
    /// output's local identifiers, so the same topology matches without asking next time.
    pub fn resolve_remap(
        &mut self,
        native: NativeOutputHandle,
        choice: RemapChoice,
        now: Duration,
    ) -> Result<MonitorId, OutputError> {
        let pending = self
            .pending_remap
            .as_mut()
            .ok_or(OutputError::InvalidState)?;
        if Some(pending.generation) != self.generation {
            return Err(OutputError::StaleGeneration);
        }
        let position = pending
            .observations
            .iter()
            .position(|observation| observation.native == native)
            .ok_or(OutputError::UnknownDisplay)?;
        if let RemapChoice::Existing(display) = choice
            && !pending.displays.contains(&display)
        {
            return Err(OutputError::UnknownDisplay);
        }
        if choice == RemapChoice::NewDisplay && self.displays.len() >= MAX_KNOWN_DISPLAYS {
            return Err(OutputError::CapacityExceeded);
        }
        let pending = self
            .pending_remap
            .as_mut()
            .ok_or(OutputError::InvalidState)?;
        let observation = pending.observations.remove(position);
        let chosen = match choice {
            RemapChoice::Existing(display) => {
                pending.displays.retain(|candidate| *candidate != display);
                display
            }
            RemapChoice::NewDisplay => {
                let id = local_display_id(self.next_display)?;
                self.next_display += 1;
                self.displays.push(KnownDisplay {
                    id,
                    platform_id: None,
                    hardware: None,
                    connector: None,
                    fallback: observation.fallback,
                    label: None,
                    assignment: None,
                    presence: Presence::Available { native },
                });
                id
            }
        };
        // Identifiers learned through an explicit choice must stay unique locally.
        for other in &mut self.displays {
            if other.id != chosen
                && observation.platform_id.is_some()
                && other.platform_id == observation.platform_id
            {
                other.platform_id = None;
            }
        }
        let known = self.find_mut(chosen).ok_or(OutputError::UnknownDisplay)?;
        known.learn(&observation);
        known.presence = if matches!(observation.role, OutputRole::MirrorTarget { .. }) {
            Presence::Parked {
                since: now,
                reason: ParkReason::MirrorTarget,
                resources_held: false,
            }
        } else if known.assignment.is_some() {
            Presence::Pending { native }
        } else {
            Presence::Available { native }
        };
        let finished = self
            .pending_remap
            .as_ref()
            .is_some_and(|pending| pending.observations.is_empty());
        if finished {
            let leftovers = self
                .pending_remap
                .take()
                .map(|pending| pending.displays)
                .unwrap_or_default();
            for id in leftovers {
                if let Some(display) = self.find_mut(id)
                    && let Presence::Parked { reason, .. } = &mut display.presence
                {
                    *reason = ParkReason::Disconnected;
                }
            }
        }
        Ok(chosen)
    }

    /// Releases output resources of displays parked longer than the grace. Assignments and
    /// settings stay parked for a later valid reconnect.
    pub fn expire_parked(&mut self, now: Duration) -> Vec<ReleasedOutput> {
        let grace = self.policy.park_grace;
        let mut released = Vec::new();
        for display in &mut self.displays {
            if let Presence::Parked {
                since,
                resources_held,
                ..
            } = &mut display.presence
                && *resources_held
                && now.saturating_sub(*since) >= grace
            {
                *resources_held = false;
                released.push(ReleasedOutput {
                    display: display.id,
                    assignment: display.assignment,
                });
            }
        }
        released
    }

    /// Captures authority to prepare a frame for an attached display.
    pub fn begin_surface_work(&self, display: MonitorId) -> Result<SurfaceWorkTicket, OutputError> {
        let generation = self.generation.ok_or(OutputError::InvalidState)?;
        let known = self.find(display).ok_or(OutputError::UnknownDisplay)?;
        match &known.presence {
            Presence::Attached { lease, token, .. } => Ok(SurfaceWorkTicket {
                display,
                lease: *lease,
                generation,
                token: Arc::clone(token),
            }),
            _ => Err(OutputError::InvalidState),
        }
    }

    /// Runs a short present transition only if the ticket's lease is still current and its work
    /// was not cancelled. A retired or replaced lease is never targeted.
    pub fn commit_present<T>(
        &self,
        ticket: &SurfaceWorkTicket,
        present: impl FnOnce(LeaseId) -> T,
    ) -> Result<T, OutputError> {
        self.accept_completion(ticket)?;
        ticket
            .token
            .commit_if_not_cancelled(|| present(ticket.lease))
            .map_err(|_| OutputError::Cancelled)
    }

    /// Validates an asynchronous completion against the display's current lease.
    pub fn accept_completion(&self, ticket: &SurfaceWorkTicket) -> Result<(), OutputError> {
        let known = self.find(ticket.display).ok_or(OutputError::RetiredLease)?;
        match &known.presence {
            Presence::Attached { lease, .. } if *lease == ticket.lease => {
                if ticket.token.is_cancelled() {
                    Err(OutputError::Cancelled)
                } else {
                    Ok(())
                }
            }
            _ => Err(OutputError::RetiredLease),
        }
    }

    fn find(&self, display: MonitorId) -> Option<&KnownDisplay> {
        self.displays.iter().find(|known| known.id == display)
    }

    fn find_mut(&mut self, display: MonitorId) -> Option<&mut KnownDisplay> {
        self.displays.iter_mut().find(|known| known.id == display)
    }
}

fn local_display_id(counter: u64) -> Result<MonitorId, OutputError> {
    let mut bytes = [0u8; ID_BYTES];
    bytes[..8].copy_from_slice(b"aw-disp\0");
    bytes[8..].copy_from_slice(&counter.to_be_bytes());
    MonitorId::new(bytes).map_err(|_| OutputError::CapacityExceeded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_redact_debug_output() {
        let hardware = HardwareFingerprint::from_local_digest([0xAB; 32]).expect("nonzero");
        let platform = PlatformDisplayId::from_local_digest([0xCD; 32]).expect("nonzero");
        let label = UserLabel::new("Left desk").expect("label");
        let text = format!("{hardware:?} {platform:?} {label:?}");
        assert!(!text.contains("171") && !text.contains("205"));
        assert!(!text.contains("Left desk"));
        assert!(HardwareFingerprint::from_local_digest([0; 32]).is_none());
    }

    #[test]
    fn text_and_policy_are_bounded() {
        assert_eq!(ConnectorName::new(""), Err(OutputError::InvalidText));
        assert_eq!(ConnectorName::new("DP\n1"), Err(OutputError::InvalidText));
        assert!(ConnectorName::new(&"x".repeat(MAX_DISPLAY_TEXT_BYTES + 1)).is_err());
        assert_eq!(
            OutputPolicy::new(MAX_PARK_GRACE + Duration::from_secs(1)),
            Err(OutputError::InvalidPolicy)
        );
    }
}
