//! Consumer-side command state for the controller (COR-010).
//!
//! This module consumes the security-owned transport (`ControllerPipe`, the canonical
//! [`Envelope`] and its acknowledgement/progress/final stream). It does not open an endpoint,
//! parse frames, or treat the handshake session ID as identity: the transport authenticates the
//! peer and checks the session before any method here runs. What it owns is the authoritative
//! state behind each operation:
//!
//! * strict, bounded payload validation before dispatch;
//! * the live scope (assignment generation and controller revision) the transport compares
//!   against `generation` and `expected_revision`;
//! * a bounded, request-ID keyed job ledger that survives client disconnects, so a reconnecting
//!   caller can read the durable state of a job instead of blindly re-issuing it;
//! * a commit step that rechecks revision and generation under the state owner, passes the
//!   transport's commit gate exactly once, and creates at most one host per assignment.
//!
//! The portable core performs no OS calls. On Windows, [`ControllerCommands`] adapts it to the
//! transport's [`Handler`](crate::Handler) trait.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Instant;

use ascii_core::AssignmentId;
use ascii_runtime::refresh::RefreshScope;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::app_feed::{
    AppFeed, MAX_SNAPSHOT_COLUMNS, MAX_SNAPSHOT_ROWS, MAX_SUBSCRIBED_TOPICS, Topic,
};
use crate::supervisor::{HostState, HostSupervisor};
use crate::{Envelope, Failure, Operation, Outcome, Rejection};

/// Most retained job records. Older terminal records are evicted first.
pub const MAX_JOB_RECORDS: usize = 256;
/// Most local displays a controller tracks.
pub const MAX_DISPLAYS: usize = 16;
/// Most installed packages tracked by this in-memory model.
pub const MAX_PACKAGES: usize = 1024;
/// Upper bound on staged import work units in one request.
pub const MAX_IMPORT_UNITS: u32 = 10_000;
const MAX_ID_BYTES: usize = 64;
/// Most refresh requests the controller owner has not yet consumed. Further requests are
/// refused instead of queued without bound.
pub const MAX_PENDING_REFRESHES: usize = 16;

/// Durable state of one job, keyed by its request ID (which is also its job ID).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobState {
    /// Accepted and staging; `percent` is the latest reported progress.
    Running { percent: u8 },
    /// Published. `revision` is the resulting controller revision, if the operation mutates.
    Succeeded { revision: Option<u64> },
    /// Terminated without publishing; nothing was committed.
    Failed { reason: Failure },
    /// Publication may have taken effect. Read authoritative state; do not retry.
    Indeterminate,
}

impl JobState {
    const fn is_terminal(self) -> bool {
        !matches!(self, Self::Running { .. })
    }

    fn to_json(self) -> Value {
        match self {
            Self::Running { percent } => json!({ "state": "running", "percent": percent }),
            Self::Succeeded { revision } => json!({ "state": "succeeded", "revision": revision }),
            Self::Failed { reason } => json!({ "state": "failed", "reason": reason }),
            Self::Indeterminate => json!({ "state": "indeterminate" }),
        }
    }
}

/// A retained job record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JobRecord {
    pub operation: Operation,
    pub state: JobState,
}

/// What a caller should do after a disconnect or an ambiguous outcome. Never re-issue a
/// mutation under a new request ID just because a connection dropped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recovery {
    /// The outcome is definite; nothing to recover.
    Done,
    /// Reconnect and replay the *same* envelope (same request ID and fingerprint). The
    /// controller returns the recorded outcome or reports the job as still running; it never
    /// runs a committed job twice.
    ReplaySameRequest,
    /// Publication may have happened: read `wallpaper.status` (job or assignment state) and
    /// decide from authoritative state. Do not retry.
    ReadStatus,
    /// The edit lost to a concurrent change. Re-read state at `current_revision` and let the
    /// user decide; never overwrite the other change automatically.
    Refresh { current_revision: u64 },
}

impl Recovery {
    /// Recovery after a transport error (disconnect, timeout) with no final outcome received.
    /// Read-only operations may simply be repeated; mutations replay the same request ID.
    #[must_use]
    pub const fn after_transport_error(operation: Operation) -> Self {
        match operation {
            operation if operation.is_read_only() => Self::Done,
            _ => Self::ReplaySameRequest,
        }
    }

    /// Recovery for a received acknowledgement or final outcome.
    #[must_use]
    pub const fn after_result(result: &Result<Outcome, Rejection>) -> Self {
        match result {
            Err(Rejection::RevisionConflict { current_revision }) => Self::Refresh {
                current_revision: *current_revision,
            },
            // A job with this ID is still running (for example on the old connection).
            Err(Rejection::Busy) => Self::ReplaySameRequest,
            Ok(Outcome::Indeterminate) => Self::ReadStatus,
            _ => Self::Done,
        }
    }
}

/// Live scope of a new request, compared by the transport before admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Scope {
    pub generation: u64,
    pub revision: Option<u64>,
}

/// Why an assignment is paused. Only [`PauseReason::User`] can be set or cleared by a client
/// command; the others are owned by the controller's session and power integration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PauseReason {
    User,
    SessionLocked,
    Power,
}

impl PauseReason {
    /// Every reason, in reporting order.
    pub const ALL: [Self; 3] = [Self::User, Self::SessionLocked, Self::Power];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::SessionLocked => "session_locked",
            Self::Power => "power",
        }
    }

    const fn bit(self) -> u8 {
        match self {
            Self::User => 1,
            Self::SessionLocked => 2,
            Self::Power => 4,
        }
    }
}

/// The set of independent pause reasons on one assignment.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PauseReasons(u8);

impl PauseReasons {
    #[must_use]
    pub const fn contains(self, reason: PauseReason) -> bool {
        self.0 & reason.bit() != 0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn set(&mut self, reason: PauseReason, active: bool) {
        if active {
            self.0 |= reason.bit();
        } else {
            self.0 &= !reason.bit();
        }
    }

    fn names(self) -> Vec<&'static str> {
        PauseReason::ALL
            .into_iter()
            .filter(|reason| self.contains(*reason))
            .map(PauseReason::name)
            .collect()
    }
}

/// A live wallpaper assignment on one display.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Assignment {
    pub id: AssignmentId,
    pub generation: u64,
    pub package_id: String,
    pub pause: PauseReasons,
}

impl Assignment {
    /// True while any pause reason is active.
    #[must_use]
    pub const fn paused(&self) -> bool {
        !self.pause.is_empty()
    }
}

/// Validated request payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    DisplaysList,
    Status {
        job: Option<String>,
    },
    Apply {
        display_id: String,
        package_id: String,
    },
    Pause {
        display_id: String,
    },
    Resume {
        display_id: String,
    },
    Stop {
        display_id: String,
    },
    Import {
        package_id: String,
        units: u32,
    },
    Refresh {
        scope: RefreshScope,
    },
    Quit,
    Cancel,
    /// APP-001: advance the active playlist; `Unsupported` while none is active.
    Next,
    /// APP-001: one page of the scene catalogue.
    ScenesList {
        offset: u32,
    },
    /// APP-001: the last presented frame of one display, at most 240 x 80 cells.
    Snapshot {
        display_id: String,
        max_cols: u16,
        max_rows: u16,
    },
    /// APP-001: topics published after cursor `since`, coalesced per 250 ms.
    Subscribe {
        topics: Vec<Topic>,
        since: u64,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScenesPayload {
    #[serde(default)]
    offset: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotPayload {
    display_id: String,
    max_cols: u16,
    max_rows: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscribePayload {
    topics: Vec<String>,
    #[serde(default)]
    since: u64,
}

fn empty_payload(payload: &Value) -> bool {
    payload.is_null() || payload.as_object().is_some_and(serde_json::Map::is_empty)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PausePayload {
    display_id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshPayload {
    scope: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyPayload {
    display_id: String,
    package_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DisplayPayload {
    display_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportPayload {
    package_id: String,
    units: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusPayload {
    #[serde(default)]
    job: Option<String>,
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn parse<T: serde::de::DeserializeOwned>(payload: &Value) -> Result<T, Rejection> {
    T::deserialize(payload).map_err(|_| Rejection::InvalidPayload)
}

/// Client commands act only on the user pause reason; lock and power reasons are never
/// client-settable, so a payload naming any other reason is rejected.
fn user_pause_target(payload: PausePayload) -> Result<String, Rejection> {
    match payload.reason.as_deref() {
        None | Some("user") => checked(payload.display_id),
        Some(_) => Err(Rejection::InvalidPayload),
    }
}

fn checked(id: String) -> Result<String, Rejection> {
    if valid_id(&id) {
        Ok(id)
    } else {
        Err(Rejection::InvalidPayload)
    }
}

impl Request {
    /// Strictly validates a payload before any scope lookup or dispatch. Unknown fields,
    /// unbounded identifiers and out-of-range work sizes are rejected, not truncated.
    pub fn parse(operation: Operation, payload: &Value) -> Result<Self, Rejection> {
        Ok(match operation {
            Operation::DisplaysList => {
                if !(payload.is_null() || payload.as_object().is_some_and(|o| o.is_empty())) {
                    return Err(Rejection::InvalidPayload);
                }
                Self::DisplaysList
            }
            Operation::WallpaperStatus => {
                let status: StatusPayload = if payload.is_null() {
                    StatusPayload { job: None }
                } else {
                    parse(payload)?
                };
                Self::Status {
                    job: status.job.map(checked).transpose()?,
                }
            }
            Operation::WallpaperApply => {
                let apply: ApplyPayload = parse(payload)?;
                Self::Apply {
                    display_id: checked(apply.display_id)?,
                    package_id: checked(apply.package_id)?,
                }
            }
            Operation::WallpaperPause => Self::Pause {
                display_id: user_pause_target(parse(payload)?)?,
            },
            Operation::WallpaperResume => Self::Resume {
                display_id: user_pause_target(parse(payload)?)?,
            },
            Operation::DesktopRefresh => Self::Refresh {
                scope: parse::<RefreshPayload>(payload)?
                    .scope
                    .parse()
                    .map_err(|_| Rejection::InvalidPayload)?,
            },
            Operation::ControllerQuit => {
                if !(payload.is_null() || payload.as_object().is_some_and(|o| o.is_empty())) {
                    return Err(Rejection::InvalidPayload);
                }
                Self::Quit
            }
            Operation::WallpaperStop => Self::Stop {
                display_id: checked(parse::<DisplayPayload>(payload)?.display_id)?,
            },
            Operation::PackageImport => {
                let import: ImportPayload = parse(payload)?;
                if !(1..=MAX_IMPORT_UNITS).contains(&import.units) {
                    return Err(Rejection::InvalidPayload);
                }
                Self::Import {
                    package_id: checked(import.package_id)?,
                    units: import.units,
                }
            }
            // The transport validates the cancel target itself.
            Operation::JobCancel => Self::Cancel,
            Operation::PlaylistNext => {
                if !empty_payload(payload) {
                    return Err(Rejection::InvalidPayload);
                }
                Self::Next
            }
            Operation::ScenesList => Self::ScenesList {
                offset: if payload.is_null() {
                    0
                } else {
                    parse::<ScenesPayload>(payload)?.offset
                },
            },
            Operation::WallpaperSnapshot => {
                // Bounds are checked on the parsed integers, before any grid is touched.
                let snapshot: SnapshotPayload = parse(payload)?;
                if !(1..=MAX_SNAPSHOT_COLUMNS).contains(&snapshot.max_cols)
                    || !(1..=MAX_SNAPSHOT_ROWS).contains(&snapshot.max_rows)
                {
                    return Err(Rejection::InvalidPayload);
                }
                Self::Snapshot {
                    display_id: checked(snapshot.display_id)?,
                    max_cols: snapshot.max_cols,
                    max_rows: snapshot.max_rows,
                }
            }
            Operation::EventsSubscribe => {
                let subscribe: SubscribePayload = parse(payload)?;
                if subscribe.topics.is_empty() || subscribe.topics.len() > MAX_SUBSCRIBED_TOPICS {
                    return Err(Rejection::InvalidPayload);
                }
                let mut topics = Vec::with_capacity(subscribe.topics.len());
                for name in &subscribe.topics {
                    let topic = Topic::parse(name).ok_or(Rejection::InvalidPayload)?;
                    if topics.contains(&topic) {
                        return Err(Rejection::InvalidPayload);
                    }
                    topics.push(topic);
                }
                Self::Subscribe {
                    topics,
                    since: subscribe.since,
                }
            }
        })
    }

    const fn display(&self) -> Option<&String> {
        match self {
            Self::Pause { display_id }
            | Self::Resume { display_id }
            | Self::Stop { display_id }
            | Self::Apply { display_id, .. } => Some(display_id),
            _ => None,
        }
    }
}

/// Bounded job ledger. A running job is never evicted.
#[derive(Default)]
struct JobLedger {
    order: VecDeque<String>,
    records: BTreeMap<String, JobRecord>,
}

impl JobLedger {
    fn get(&self, id: &str) -> Option<JobRecord> {
        self.records.get(id).copied()
    }

    fn set(&mut self, id: &str, record: JobRecord) -> Result<(), Rejection> {
        if let Some(existing) = self.records.get_mut(id) {
            *existing = record;
            return Ok(());
        }
        if self.records.len() >= MAX_JOB_RECORDS {
            let records = &self.records;
            let position = self
                .order
                .iter()
                .position(|old| records.get(old).is_some_and(|r| r.state.is_terminal()))
                .ok_or(Rejection::Busy)?;
            if let Some(old) = self.order.remove(position) {
                self.records.remove(&old);
            }
        }
        self.order.push_back(id.to_owned());
        self.records.insert(id.to_owned(), record);
        Ok(())
    }
}

/// Most entries in each list of a [`HostReport`].
pub const MAX_HOST_REPORT_ENTRIES: usize = 32;

/// One display as the live host sees it: its local controller ID, physical bounds and whether
/// a wallpaper surface currently covers it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostDisplay {
    pub display_id: String,
    pub left_px: i32,
    pub top_px: i32,
    pub width_px: u32,
    pub height_px: u32,
    pub surface: &'static str,
}

/// A named component or permission and its state. Both strings are fixed vocabulary chosen by
/// first-party code, never free text from a peer, a window or a path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostComponent {
    pub name: &'static str,
    pub state: &'static str,
}

/// Live facts the controller owner publishes for `wallpaper status` and `asciiwall doctor`:
/// host adapter and support tier, health, displays, workers and permission states.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostReport {
    pub adapter: &'static str,
    pub support_tier: &'static str,
    pub health: &'static str,
    pub displays: Vec<HostDisplay>,
    pub workers: Vec<HostComponent>,
    pub permissions: Vec<HostComponent>,
}

impl HostReport {
    fn to_json(&self) -> Value {
        let pairs = |items: &[HostComponent]| -> Vec<Value> {
            items
                .iter()
                .take(MAX_HOST_REPORT_ENTRIES)
                .map(|item| json!({ "name": item.name, "state": item.state }))
                .collect()
        };
        let displays: Vec<Value> = self
            .displays
            .iter()
            .take(MAX_HOST_REPORT_ENTRIES)
            .map(|display| {
                json!({
                    "display_id": display.display_id,
                    "left_px": display.left_px,
                    "top_px": display.top_px,
                    "width_px": display.width_px,
                    "height_px": display.height_px,
                    "surface": display.surface,
                })
            })
            .collect();
        json!({
            "adapter": self.adapter,
            "support_tier": self.support_tier,
            "health": self.health,
            "displays": displays,
            "workers": pairs(&self.workers),
            "permissions": pairs(&self.permissions),
        })
    }
}

/// Authoritative controller-side command state. All mutation happens under one owner (wrap it
/// in a mutex shared by the pipe owner and the job worker); every method is short and bounded.
pub struct CommandState {
    revision: u64,
    displays: Vec<String>,
    assignments: BTreeMap<String, Assignment>,
    packages: BTreeSet<String>,
    jobs: JobLedger,
    next_generation: u64,
    next_assignment: u128,
    hosts: HostSupervisor,
    refreshes: VecDeque<RefreshScope>,
    quit_requested: bool,
    host_report: Option<HostReport>,
    feed: AppFeed,
}

/// Construction error for [`CommandState`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandError {
    InvalidDisplays,
}

impl CommandState {
    /// `displays` are local, controller-assigned display IDs (not portable hardware identity).
    pub fn new(displays: Vec<String>) -> Result<Self, CommandError> {
        if displays.is_empty() {
            return Err(CommandError::InvalidDisplays);
        }
        Self::check_displays(&displays)?;
        Ok(Self::with_displays(displays))
    }

    /// A controller whose host has not enumerated displays yet. Display-scoped requests are
    /// rejected until [`Self::replace_displays`] publishes the live set.
    #[must_use]
    pub fn awaiting_displays() -> Self {
        Self::with_displays(Vec::new())
    }

    fn check_displays(displays: &[String]) -> Result<(), CommandError> {
        let unique: BTreeSet<_> = displays.iter().collect();
        if displays.len() > MAX_DISPLAYS
            || unique.len() != displays.len()
            || !displays.iter().all(|d| valid_id(d))
        {
            return Err(CommandError::InvalidDisplays);
        }
        Ok(())
    }

    fn with_displays(displays: Vec<String>) -> Self {
        Self {
            revision: 0,
            displays,
            assignments: BTreeMap::new(),
            packages: BTreeSet::new(),
            jobs: JobLedger::default(),
            next_generation: 1,
            next_assignment: 1,
            hosts: HostSupervisor::new(),
            refreshes: VecDeque::new(),
            quit_requested: false,
            host_report: None,
            feed: AppFeed::default(),
        }
    }

    /// APP-001 state for the settings app: notifications, scenes, snapshots, playlist hook.
    #[must_use]
    pub const fn feed(&self) -> &AppFeed {
        &self.feed
    }

    pub const fn feed_mut(&mut self) -> &mut AppFeed {
        &mut self.feed
    }

    /// The assignment notification: the revision and every display's assignment.
    fn notify_assignments(&mut self) {
        let assignments: Vec<Value> = self
            .assignments
            .iter()
            .map(|(display, assignment)| {
                json!({
                    "display_id": display,
                    "package_id": assignment.package_id,
                    "generation": assignment.generation,
                    "paused": assignment.paused(),
                    "pause_reasons": assignment.pause.names(),
                })
            })
            .collect();
        let payload = json!({ "revision": self.revision, "assignments": assignments });
        self.feed.notify(Topic::Assignment, payload, Instant::now());
    }

    /// Local display IDs the controller currently accepts.
    #[must_use]
    pub fn displays(&self) -> &[String] {
        &self.displays
    }

    /// Live assignments by display ID.
    pub fn assignments(&self) -> impl Iterator<Item = (&str, &Assignment)> {
        self.assignments
            .iter()
            .map(|(display, assignment)| (display.as_str(), assignment))
    }

    /// Publishes the host's current display set (the owner calls this after a topology change).
    /// Assignments on displays that disappeared are retired with their hosts. Returns whether
    /// anything changed; a change is one new revision, so a client decision based on the old
    /// topology conflicts instead of acting on the wrong display.
    pub fn replace_displays(&mut self, displays: Vec<String>) -> Result<bool, CommandError> {
        Self::check_displays(&displays)?;
        if displays == self.displays {
            return Ok(false);
        }
        let removed: Vec<String> = self
            .assignments
            .keys()
            .filter(|display| !displays.contains(display))
            .cloned()
            .collect();
        for display in removed {
            if let Some(old) = self.assignments.remove(&display) {
                self.hosts.retire(old.id);
            }
        }
        self.displays = displays;
        self.revision += 1;
        let payload = json!({ "revision": self.revision, "displays": self.displays });
        self.feed.notify(Topic::Displays, payload, Instant::now());
        self.notify_assignments();
        Ok(true)
    }

    /// Publishes a change decided by the controller owner itself (its own UI, startup restore,
    /// built-in package registration), never reachable from a client request. It runs the same
    /// validation and publication as a client commit, without an envelope or commit gate.
    pub fn owner_publish(&mut self, request: &Request) -> Outcome {
        if matches!(
            request,
            Request::Status { .. }
                | Request::DisplaysList
                | Request::Refresh { .. }
                | Request::Quit
                | Request::Cancel
                | Request::Next
                | Request::ScenesList { .. }
                | Request::Snapshot { .. }
                | Request::Subscribe { .. }
        ) || self.scope(request).is_err()
        {
            return Outcome::Failed {
                reason: Failure::OperationFailed,
            };
        }
        if let Request::Import { package_id, .. } = request
            && !self.packages.contains(package_id)
            && self.packages.len() >= MAX_PACKAGES
        {
            return Outcome::Failed {
                reason: Failure::OperationFailed,
            };
        }
        self.publish(request)
    }

    /// Replaces the live host facts reported by `wallpaper status`. Observational only: it does
    /// not advance the revision.
    pub fn set_host_report(&mut self, mut report: HostReport) {
        report.displays.truncate(MAX_HOST_REPORT_ENTRIES);
        report.workers.truncate(MAX_HOST_REPORT_ENTRIES);
        report.permissions.truncate(MAX_HOST_REPORT_ENTRIES);
        report
            .displays
            .retain(|display| valid_id(&display.display_id));
        self.feed
            .notify(Topic::Status, report.to_json(), Instant::now());
        self.host_report = Some(report);
    }

    /// The live host facts last published by the owner.
    #[must_use]
    pub const fn host_report(&self) -> Option<&HostReport> {
        self.host_report.as_ref()
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn assignment(&self, display_id: &str) -> Option<&Assignment> {
        self.assignments.get(display_id)
    }

    #[must_use]
    pub fn is_installed(&self, package_id: &str) -> bool {
        self.packages.contains(package_id)
    }

    #[must_use]
    pub fn job(&self, request_id: &str) -> Option<JobRecord> {
        self.jobs.get(request_id)
    }

    /// Takes the oldest accepted refresh request. The controller owner performs exactly that
    /// scope against its live subsystems; accepting a request never performs it here.
    pub fn take_refresh(&mut self) -> Option<RefreshScope> {
        self.refreshes.pop_front()
    }

    /// True once an authorized client asked the controller to shut down gracefully.
    #[must_use]
    pub const fn quit_requested(&self) -> bool {
        self.quit_requested
    }

    /// Sets or clears a controller-owned pause reason (session lock, power). Returns whether
    /// the set changed; a change is one new revision. Client commands can never reach this.
    pub fn set_system_pause(
        &mut self,
        display_id: &str,
        reason: PauseReason,
        active: bool,
    ) -> bool {
        debug_assert!(reason != PauseReason::User);
        let Some(assignment) = self.assignments.get_mut(display_id) else {
            return false;
        };
        if assignment.pause.contains(reason) == active {
            return false;
        }
        assignment.pause.set(reason, active);
        self.revision += 1;
        self.notify_assignments();
        true
    }

    /// Accepts a refresh or quit request. Neither changes settings or assignments, so neither
    /// advances the revision; an `expected_revision` the transport supplied was already checked.
    pub fn control(&mut self, request: &Request) -> Outcome {
        let result = match request {
            Request::Refresh { scope } => {
                if self.refreshes.len() >= MAX_PENDING_REFRESHES {
                    return Outcome::Failed {
                        reason: Failure::OperationFailed,
                    };
                }
                self.refreshes.push_back(*scope);
                json!({ "scope": scope.name(), "accepted": true })
            }
            Request::Quit => {
                self.quit_requested = true;
                json!({ "quit": "requested" })
            }
            Request::Next => {
                if !self.feed.request_next() {
                    return Outcome::Failed {
                        reason: Failure::Unsupported,
                    };
                }
                json!({ "next": "requested" })
            }
            _ => {
                return Outcome::Failed {
                    reason: Failure::OperationFailed,
                };
            }
        };
        Outcome::Succeeded {
            revision: Some(self.revision),
            result,
        }
    }

    /// Host supervision for the assignments this state owns.
    #[must_use]
    pub const fn hosts(&self) -> &HostSupervisor {
        &self.hosts
    }

    pub const fn hosts_mut(&mut self) -> &mut HostSupervisor {
        &mut self.hosts
    }

    /// Resolves the authoritative live scope of a new request. Assignment-scoped commands use
    /// the assignment's current generation; a retired or replaced assignment's old generation
    /// can never match again.
    pub fn scope(&self, request: &Request) -> Result<Scope, Rejection> {
        if let Some(display) = request.display()
            && !self.displays.contains(display)
        {
            return Err(Rejection::InvalidPayload);
        }
        if let Request::Apply { package_id, .. } = request
            && !self.packages.contains(package_id)
        {
            // Apply only what an earlier import installed; never fetch or install implicitly.
            return Err(Rejection::InvalidPayload);
        }
        let revision = Some(self.revision);
        Ok(match request {
            Request::Pause { display_id }
            | Request::Resume { display_id }
            | Request::Stop { display_id } => {
                let assignment = self
                    .assignments
                    .get(display_id)
                    .ok_or(Rejection::StaleGeneration)?;
                Scope {
                    generation: assignment.generation,
                    revision,
                }
            }
            Request::Cancel => Scope {
                generation: 0,
                revision: None,
            },
            _ => Scope {
                generation: 0,
                revision,
            },
        })
    }

    /// Records an accepted job before staging starts. Returns a previously recorded definite
    /// outcome instead, so a replay of a committed (or indeterminate) job never runs twice even
    /// after the transport's short replay window has expired.
    pub fn begin_job(
        &mut self,
        request_id: &str,
        operation: Operation,
    ) -> Result<Option<JobState>, Rejection> {
        if let Some(record) = self.jobs.get(request_id) {
            if record.operation != operation {
                return Err(Rejection::IdempotencyConflict);
            }
            match record.state {
                JobState::Succeeded { .. } | JobState::Indeterminate => {
                    return Ok(Some(record.state));
                }
                JobState::Running { .. } => return Err(Rejection::Busy),
                // Nothing was committed: staging may run again under the same ID.
                JobState::Failed { .. } => {}
            }
        }
        self.jobs.set(
            request_id,
            JobRecord {
                operation,
                state: JobState::Running { percent: 0 },
            },
        )?;
        Ok(None)
    }

    /// Updates a running job's durable progress.
    pub fn progress(&mut self, request_id: &str, percent: u8) {
        if let Some(record) = self.jobs.records.get_mut(request_id)
            && let JobState::Running { percent: last } = &mut record.state
            && percent < 100
            && percent > *last
        {
            *last = percent;
        }
    }

    /// Records a job's terminal state, as reported by the transport's actual final outcome.
    pub fn finish_job(&mut self, request_id: &str, outcome: &Outcome) {
        let state = match outcome {
            Outcome::Succeeded { revision, .. } | Outcome::SucceededWithoutResult { revision } => {
                JobState::Succeeded {
                    revision: *revision,
                }
            }
            Outcome::Failed { reason } => JobState::Failed { reason: *reason },
            Outcome::Indeterminate => JobState::Indeterminate,
        };
        if let Some(record) = self.jobs.records.get_mut(request_id) {
            record.state = state;
        }
    }

    /// Answers a snapshot read for one client session (the transport's session ID), applying
    /// the per-client rate bound. Never renders: the answer is the last mirrored frame.
    pub fn read_snapshot(&mut self, session: &str, request: &Request, now: Instant) -> Outcome {
        let Request::Snapshot {
            display_id,
            max_cols,
            max_rows,
        } = request
        else {
            return Outcome::Failed {
                reason: Failure::OperationFailed,
            };
        };
        if !self.displays.contains(display_id) {
            return Outcome::Failed {
                reason: Failure::OperationFailed,
            };
        }
        match self
            .feed
            .read_snapshot(session, display_id, *max_cols, *max_rows, now)
        {
            Ok(Some(result)) => Outcome::Succeeded {
                revision: Some(self.revision),
                result,
            },
            Ok(None) => Outcome::Succeeded {
                revision: Some(self.revision),
                result: json!({ "display_id": display_id, "frame": "not_presented" }),
            },
            Err(_) => Outcome::Failed {
                reason: Failure::RateLimited,
            },
        }
    }

    /// Answers a subscription after publishing payloads whose coalescing window passed.
    pub fn read_subscription(&mut self, request: &Request, now: Instant) -> Outcome {
        self.feed.flush(now);
        self.read(request)
    }

    /// Answers read-only requests from authoritative state.
    pub fn read(&self, request: &Request) -> Outcome {
        let result = match request {
            Request::DisplaysList => json!({ "displays": self.displays }),
            Request::Status { job: Some(job) } => match self.jobs.get(job) {
                Some(record) => json!({
                    "job": job,
                    "operation": record.operation.name(),
                    "status": record.state.to_json(),
                }),
                None => json!({ "job": job, "status": { "state": "unknown" } }),
            },
            Request::Status { job: None } => {
                let assignments: Vec<Value> = self
                    .assignments
                    .iter()
                    .map(|(display, a)| {
                        let host = host_state_name(self.hosts.state(a.id));
                        json!({
                            "display_id": display,
                            "package_id": a.package_id,
                            "generation": a.generation,
                            "paused": a.paused(),
                            "pause_reasons": a.pause.names(),
                            "effective_state": effective_state(a, host),
                            "host": host,
                        })
                    })
                    .collect();
                json!({
                    "revision": self.revision,
                    "assignments": assignments,
                    "capabilities": capabilities(),
                    "host_report": self.host_report.as_ref().map(HostReport::to_json),
                    "playlist_active": self.feed.playlist_active(),
                })
            }
            Request::ScenesList { offset } => self.feed.scenes_page(*offset),
            Request::Subscribe { topics, since } => self.feed.subscription(topics, *since),
            _ => {
                return Outcome::Failed {
                    reason: Failure::OperationFailed,
                };
            }
        };
        Outcome::Succeeded {
            revision: Some(self.revision),
            result,
        }
    }

    /// Rechecks generation and revision under the state owner, passes `gate` (the transport's
    /// commit gate) exactly once, then publishes. A failed check or gate publishes nothing.
    pub fn commit(
        &mut self,
        request: &Request,
        envelope: &Envelope,
        gate: impl FnOnce() -> Result<(), Failure>,
    ) -> Outcome {
        let scope = match self.scope(request) {
            Ok(scope) => scope,
            Err(_) => {
                return Outcome::Failed {
                    reason: Failure::OperationFailed,
                };
            }
        };
        // A concurrent edit published between admission and commit: do not overwrite it.
        if scope.generation != envelope.generation || scope.revision != envelope.expected_revision {
            return Outcome::Failed {
                reason: Failure::OperationFailed,
            };
        }
        if let Request::Import { package_id, .. } = request
            && !self.packages.contains(package_id)
            && self.packages.len() >= MAX_PACKAGES
        {
            return Outcome::Failed {
                reason: Failure::OperationFailed,
            };
        }
        if let Request::Apply { package_id, .. } = request
            && !self.packages.contains(package_id)
        {
            return Outcome::Failed {
                reason: Failure::OperationFailed,
            };
        }
        if let Err(reason) = gate() {
            return Outcome::Failed { reason };
        }
        self.publish(request)
    }

    fn publish(&mut self, request: &Request) -> Outcome {
        let result = match request {
            Request::Import { package_id, .. } => {
                // Deduplicate by package: importing the same package again installs nothing.
                let installed = self.packages.insert(package_id.clone());
                json!({ "package_id": package_id, "installed": installed })
            }
            Request::Apply {
                display_id,
                package_id,
            } => {
                if let Some(current) = self.assignments.get(display_id)
                    && current.package_id == *package_id
                    && self.hosts.state(current.id).is_some()
                {
                    // Same package already assigned: reuse the existing host and generation.
                    let generation = current.generation;
                    self.revision += 1;
                    self.notify_assignments();
                    return Outcome::Succeeded {
                        revision: Some(self.revision),
                        result: json!({
                            "display_id": display_id,
                            "generation": generation,
                            "host_created": false,
                        }),
                    };
                }
                if let Some(old) = self.assignments.remove(display_id) {
                    self.hosts.retire(old.id);
                }
                let id = self.allocate_assignment();
                let generation = self.next_generation;
                self.next_generation += 1;
                let host_created = self.hosts.register(id).is_ok();
                self.assignments.insert(
                    display_id.clone(),
                    Assignment {
                        id,
                        generation,
                        package_id: package_id.clone(),
                        pause: PauseReasons::default(),
                    },
                );
                json!({
                    "display_id": display_id,
                    "generation": generation,
                    "host_created": host_created,
                })
            }
            Request::Pause { display_id } | Request::Resume { display_id } => {
                let pause = matches!(request, Request::Pause { .. });
                // Only the user reason changes: a resume never clears a lock or power pause.
                let mut reasons = PauseReasons::default();
                if let Some(assignment) = self.assignments.get_mut(display_id) {
                    assignment.pause.set(PauseReason::User, pause);
                    reasons = assignment.pause;
                }
                json!({
                    "display_id": display_id,
                    "paused": !reasons.is_empty(),
                    "pause_reasons": reasons.names(),
                })
            }
            Request::Stop { display_id } => {
                if let Some(old) = self.assignments.remove(display_id) {
                    self.hosts.retire(old.id);
                }
                json!({ "display_id": display_id, "stopped": true })
            }
            _ => {
                return Outcome::Failed {
                    reason: Failure::OperationFailed,
                };
            }
        };
        self.revision += 1;
        if !matches!(request, Request::Import { .. }) {
            self.notify_assignments();
        }
        Outcome::Succeeded {
            revision: Some(self.revision),
            result,
        }
    }

    fn allocate_assignment(&mut self) -> AssignmentId {
        loop {
            let value = self.next_assignment;
            self.next_assignment = self.next_assignment.wrapping_add(1);
            if let Ok(id) = AssignmentId::new(value.to_le_bytes()) {
                return id;
            }
        }
    }

    /// Reports an owned host exit for `display_id`'s current connection. Only that assignment
    /// moves to recovery; every other assignment keeps its host.
    pub fn host_exited(
        &mut self,
        ticket: crate::supervisor::HostTicket,
        now: Instant,
    ) -> Result<crate::RestartDecision, crate::supervisor::HostError> {
        self.hosts.disconnected(ticket, now)
    }
}

/// What the assignment is actually doing, from its pause reasons and host.
fn effective_state(assignment: &Assignment, host: &str) -> &'static str {
    if assignment.paused() {
        "paused"
    } else if host == "connected" {
        "running"
    } else {
        "starting_or_recovering"
    }
}

/// Operations and refresh scopes this controller accepts, reported by `wallpaper status`.
fn capabilities() -> Value {
    let scopes: Vec<&str> = RefreshScope::ALL
        .into_iter()
        .map(RefreshScope::name)
        .collect();
    json!({
        "protocol_version": crate::PROTOCOL_VERSION,
        "operations": [
            Operation::DisplaysList.name(),
            Operation::WallpaperStatus.name(),
            Operation::WallpaperApply.name(),
            Operation::WallpaperPause.name(),
            Operation::WallpaperResume.name(),
            Operation::WallpaperStop.name(),
            Operation::PackageImport.name(),
            Operation::DesktopRefresh.name(),
            Operation::ControllerQuit.name(),
            Operation::JobCancel.name(),
            Operation::PlaylistNext.name(),
            Operation::ScenesList.name(),
            Operation::WallpaperSnapshot.name(),
            Operation::EventsSubscribe.name(),
        ],
        "topics": Topic::ALL.map(Topic::name),
        "refresh_scopes": scopes,
        "pause_reasons": PauseReason::ALL.map(PauseReason::name),
        "max_displays": MAX_DISPLAYS,
    })
}

const fn host_state_name(state: Option<HostState>) -> &'static str {
    match state {
        Some(HostState::AwaitingLaunch) => "awaiting_launch",
        Some(HostState::Connected) => "connected",
        Some(HostState::Backoff(_)) => "recovering",
        Some(HostState::Disabled) => "disabled",
        None => "none",
    }
}

#[cfg(windows)]
pub use self::windows::{ControllerCommands, ImportStager, NoStaging, Permissions, Waker};

#[cfg(windows)]
mod windows {
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::Instant;

    use serde_json::Value;

    use super::{CommandState, JobState, Request};
    use crate::{
        AuthorizedScope, Envelope, Failure, Handler, JobContext, Operation, Outcome, PeerIdentity,
        Rejection,
    };

    /// Staging for a package import, run on the job worker in bounded units. Must return
    /// promptly; poll `cancellation` and stop when it is signalled.
    pub trait ImportStager: Sync {
        fn stage_unit(
            &self,
            package_id: &str,
            unit: u32,
            cancellation: &ascii_core::CancellationToken,
        ) -> Result<(), Failure>;
    }

    /// Stager with no work, for imports whose content is already validated.
    pub struct NoStaging;

    impl ImportStager for NoStaging {
        fn stage_unit(
            &self,
            _: &str,
            _: u32,
            _: &ascii_core::CancellationToken,
        ) -> Result<(), Failure> {
            Ok(())
        }
    }

    /// Operations the authenticated principal may invoke. Recognition is not authorization.
    #[derive(Clone, Copy, Debug)]
    pub struct Permissions {
        pub read: bool,
        pub mutate: bool,
        pub cancel: bool,
    }

    impl Permissions {
        pub const ALL: Self = Self {
            read: true,
            mutate: true,
            cancel: true,
        };
        pub const READ_ONLY: Self = Self {
            read: true,
            mutate: false,
            cancel: false,
        };

        const fn allows(self, operation: Operation) -> bool {
            match operation {
                operation if operation.is_read_only() => self.read,
                Operation::JobCancel => self.cancel,
                _ => self.mutate,
            }
        }
    }

    /// First-party [`Handler`] over [`CommandState`]. The transport has already authenticated
    /// the peer's OS identity and checked the handshake session before any method here runs;
    /// nothing here treats a session or request ID as a credential.
    /// Called after a client request changed what the owner must act on.
    pub type Waker = Arc<dyn Fn() + Send + Sync>;

    pub struct ControllerCommands<S = NoStaging> {
        state: Mutex<CommandState>,
        permissions: Permissions,
        stager: S,
        waker: Mutex<Option<Waker>>,
    }

    impl<S: ImportStager> ControllerCommands<S> {
        pub const fn new(state: CommandState, permissions: Permissions, stager: S) -> Self {
            Self {
                state: Mutex::new(state),
                permissions,
                stager,
                waker: Mutex::new(None),
            }
        }

        /// Installs the owner's wake function (APP-001). The owner blocks on its own event
        /// sources; after a client request that it must act on (any mutation, refresh, quit,
        /// next, or a snapshot read that needs a mirrored frame) this function is called once
        /// from the pipe thread. It must only signal, never call back into this handler.
        pub fn set_waker(&self, waker: Waker) {
            if let Ok(mut slot) = self.waker.lock() {
                *slot = Some(waker);
            }
        }

        fn wake(&self) {
            let waker = self.waker.lock().ok().and_then(|slot| slot.clone());
            if let Some(waker) = waker {
                waker();
            }
        }

        /// Locks the authoritative state, for the owner's host supervision and status reads.
        /// Fails closed if a previous holder panicked mid-update.
        pub fn state(&self) -> Option<MutexGuard<'_, CommandState>> {
            self.state.lock().ok()
        }

        fn run(&self, request: &Request, envelope: &Envelope, job: &JobContext) -> Outcome {
            if let Request::Import { package_id, units } = request {
                for unit in 0..*units {
                    if let Err(reason) = job.checkpoint() {
                        return Outcome::Failed { reason };
                    }
                    if let Err(reason) =
                        self.stager.stage_unit(package_id, unit, job.cancellation())
                    {
                        return Outcome::Failed { reason };
                    }
                    let percent =
                        u8::try_from(u64::from(unit) * 99 / u64::from(*units)).unwrap_or(99);
                    if job.report_progress(percent).is_ok()
                        && let Some(mut state) = self.state()
                    {
                        state.progress(&envelope.request_id, percent);
                    }
                }
                if let Err(reason) = job.checkpoint() {
                    return Outcome::Failed { reason };
                }
            }
            let Some(mut state) = self.state() else {
                return Outcome::Failed {
                    reason: Failure::OperationFailed,
                };
            };
            state.commit(request, envelope, || job.begin_commit())
        }
    }

    impl<S: ImportStager> Handler for ControllerCommands<S> {
        fn authorize(
            &self,
            _peer: &PeerIdentity,
            operation: Operation,
            payload: &Value,
        ) -> Result<(), Rejection> {
            if !self.permissions.allows(operation) {
                return Err(Rejection::Unauthorized);
            }
            Request::parse(operation, payload).map(|_| ())
        }

        fn resolve_scope(
            &self,
            operation: Operation,
            payload: &Value,
        ) -> Result<AuthorizedScope, Rejection> {
            let request = Request::parse(operation, payload)?;
            let state = self.state().ok_or(Rejection::Busy)?;
            let scope = state.scope(&request)?;
            Ok(AuthorizedScope {
                generation: scope.generation,
                revision: scope.revision,
            })
        }

        fn execute(&self, operation: Operation, envelope: &Envelope, job: &JobContext) -> Outcome {
            let Ok(request) = Request::parse(operation, &envelope.payload) else {
                return Outcome::Failed {
                    reason: Failure::OperationFailed,
                };
            };
            if !operation.requires_revision() {
                let now = Instant::now();
                let (outcome, wake) = self.state().map_or(
                    (
                        Outcome::Failed {
                            reason: Failure::OperationFailed,
                        },
                        false,
                    ),
                    |mut state| match request {
                        Request::Refresh { .. } | Request::Quit | Request::Next => {
                            (state.control(&request), true)
                        }
                        Request::Snapshot { .. } => {
                            let outcome = state.read_snapshot(&envelope.session_id, &request, now);
                            // The owner mirrors frames only on demand: wake it when this
                            // display has no mirrored frame yet.
                            let missing = match &request {
                                Request::Snapshot { display_id, .. } => {
                                    !state.feed().has_snapshot(display_id)
                                }
                                _ => false,
                            };
                            (outcome, missing)
                        }
                        Request::Subscribe { .. } => {
                            (state.read_subscription(&request, now), false)
                        }
                        _ => (state.read(&request), false),
                    },
                );
                if wake {
                    self.wake();
                }
                return outcome;
            }
            let previous = match self.state() {
                Some(mut state) => state.begin_job(&envelope.request_id, operation),
                None => Err(Rejection::Busy),
            };
            match previous {
                Ok(None) => {}
                Ok(Some(JobState::Succeeded { revision })) => {
                    // Already published under this ID: report it without publishing again.
                    return match job.begin_commit() {
                        Ok(()) => Outcome::SucceededWithoutResult { revision },
                        Err(reason) => Outcome::Failed { reason },
                    };
                }
                Ok(Some(_)) => return Outcome::Indeterminate,
                Err(_) => {
                    return Outcome::Failed {
                        reason: Failure::OperationFailed,
                    };
                }
            }
            let outcome = self.run(&request, envelope, job);
            // A successful mutation always passed the commit gate inside `run`.
            if let Some(mut state) = self.state() {
                state.finish_job(&envelope.request_id, &outcome);
            }
            self.wake();
            outcome
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn displays_must_be_unique_bounded_ids() {
        assert!(CommandState::new(vec!["d1".into(), "d2".into()]).is_ok());
        for bad in [
            vec![],
            vec!["d1".into(), "d1".into()],
            vec!["bad id".into()],
        ] {
            assert_eq!(
                CommandState::new(bad).err(),
                Some(CommandError::InvalidDisplays)
            );
        }
    }

    #[test]
    fn payloads_are_strict_and_bounded() {
        let op = Operation::WallpaperApply;
        assert!(Request::parse(op, &json!({"display_id":"d1","package_id":"p"})).is_ok());
        for bad in [
            json!({"display_id":"d1"}),
            json!({"display_id":"d1","package_id":"p","extra":1}),
            json!({"display_id":"d 1","package_id":"p"}),
            json!({"display_id":"x".repeat(65),"package_id":"p"}),
            json!(null),
        ] {
            assert_eq!(Request::parse(op, &bad), Err(Rejection::InvalidPayload));
        }
        assert_eq!(
            Request::parse(
                Operation::PackageImport,
                &json!({"package_id":"p","units":0})
            ),
            Err(Rejection::InvalidPayload)
        );
        assert_eq!(
            Request::parse(Operation::DisplaysList, &json!({"x":1})),
            Err(Rejection::InvalidPayload)
        );
    }

    #[test]
    fn app_requests_are_strict_and_an_oversize_snapshot_is_refused_at_parse() {
        // Snapshot bounds are checked on the parsed integers: an oversize or empty grid is
        // refused before the controller looks at any frame, and a value past u16 never parses.
        let snapshot = Operation::WallpaperSnapshot;
        assert_eq!(
            Request::parse(
                snapshot,
                &json!({"display_id":"d1","max_cols":240,"max_rows":80})
            ),
            Ok(Request::Snapshot {
                display_id: "d1".into(),
                max_cols: 240,
                max_rows: 80,
            })
        );
        for bad in [
            json!({"display_id":"d1","max_cols":241,"max_rows":80}),
            json!({"display_id":"d1","max_cols":240,"max_rows":81}),
            json!({"display_id":"d1","max_cols":0,"max_rows":10}),
            json!({"display_id":"d1","max_cols":65_536,"max_rows":10}),
            json!({"display_id":"d1","max_cols":4_294_967_296_u64,"max_rows":10}),
            json!({"display_id":"d1","max_cols":-1,"max_rows":10}),
            json!({"display_id":"d 1","max_cols":10,"max_rows":10}),
            json!({"display_id":"d1","max_cols":10,"max_rows":10,"render":true}),
            json!({"display_id":"d1"}),
        ] {
            assert_eq!(
                Request::parse(snapshot, &bad),
                Err(Rejection::InvalidPayload),
                "{bad}"
            );
        }

        let subscribe = Operation::EventsSubscribe;
        assert_eq!(
            Request::parse(
                subscribe,
                &json!({"topics":["status","settings"],"since":7})
            ),
            Ok(Request::Subscribe {
                topics: vec![Topic::Status, Topic::Settings],
                since: 7,
            })
        );
        for bad in [
            json!({"topics":[]}),
            json!({"topics":["status","displays","assignment","settings","library"]}),
            json!({"topics":["status","status"]}),
            json!({"topics":["keyboard"]}),
            json!({"topics":["status"],"push":true}),
        ] {
            assert_eq!(
                Request::parse(subscribe, &bad),
                Err(Rejection::InvalidPayload),
                "{bad}"
            );
        }

        assert_eq!(
            Request::parse(Operation::PlaylistNext, &json!(null)),
            Ok(Request::Next)
        );
        assert_eq!(
            Request::parse(Operation::PlaylistNext, &json!({"index":2})),
            Err(Rejection::InvalidPayload)
        );
        assert_eq!(
            Request::parse(Operation::ScenesList, &json!(null)),
            Ok(Request::ScenesList { offset: 0 })
        );
        assert_eq!(
            Request::parse(Operation::ScenesList, &json!({"offset":512})),
            Ok(Request::ScenesList { offset: 512 })
        );
        assert_eq!(
            Request::parse(Operation::ScenesList, &json!({"offset":-1})),
            Err(Rejection::InvalidPayload)
        );
    }

    #[test]
    fn app_requests_answer_from_controller_state_without_rendering() {
        let mut state = CommandState::new(vec!["d1".into()]).unwrap();
        let now = Instant::now();
        // Next without a playlist is Unsupported, never a fake success.
        assert_eq!(
            state.control(&Request::Next),
            Outcome::Failed {
                reason: Failure::Unsupported
            }
        );
        state.feed_mut().set_playlist_active(true);
        assert!(matches!(
            state.control(&Request::Next),
            Outcome::Succeeded { .. }
        ));

        // A snapshot of an unknown display fails; before any presented frame the answer says
        // so instead of rendering one.
        let snapshot = |display: &str| Request::Snapshot {
            display_id: display.into(),
            max_cols: 40,
            max_rows: 12,
        };
        assert_eq!(
            state.read_snapshot("client", &snapshot("d9"), now),
            Outcome::Failed {
                reason: Failure::OperationFailed
            }
        );
        let Outcome::Succeeded { result, .. } = state.read_snapshot("client", &snapshot("d1"), now)
        else {
            panic!("snapshot read failed");
        };
        assert_eq!(result["frame"], "not_presented");

        // The scene list is the published catalogue, paged.
        state
            .feed_mut()
            .publish_scenes(vec![crate::app_feed::SceneEntry {
                package_id: "scene.particles".into(),
                title: "Particles".into(),
                features: vec!["pointer:repel".into()],
            }]);
        let Outcome::Succeeded { result, .. } = state.read(&Request::ScenesList { offset: 0 })
        else {
            panic!("scene list failed");
        };
        assert_eq!(result["scenes"][0]["package_id"], "scene.particles");

        // An apply publishes an assignment notification carrying its committed revision.
        state.packages.insert("p".into());
        let envelope = Envelope {
            protocol_version: crate::PROTOCOL_VERSION,
            session_id: String::new(),
            request_id: "r".into(),
            generation: 0,
            operation: String::new(),
            expected_revision: Some(0),
            payload: Value::Null,
        };
        state.commit(
            &Request::Apply {
                display_id: "d1".into(),
                package_id: "p".into(),
            },
            &envelope,
            || Ok(()),
        );
        let later = Instant::now() + Duration::from_secs(1);
        let Outcome::Succeeded { result, .. } = state.read_subscription(
            &Request::Subscribe {
                topics: vec![Topic::Assignment],
                since: 0,
            },
            later,
        ) else {
            panic!("subscription failed");
        };
        let notification = &result["notifications"][0];
        assert_eq!(notification["topic"], "assignment");
        assert_eq!(notification["payload"]["revision"], json!(state.revision()));
        assert_eq!(notification["payload"]["assignments"][0]["package_id"], "p");
        // Reading again from the returned cursor yields nothing new.
        let cursor = result["cursor"].as_u64().unwrap();
        let Outcome::Succeeded { result, .. } = state.read_subscription(
            &Request::Subscribe {
                topics: vec![Topic::Assignment],
                since: cursor,
            },
            later,
        ) else {
            panic!("subscription failed");
        };
        assert_eq!(result["notifications"], json!([]));
    }

    #[test]
    fn refresh_and_quit_payloads_are_strict() {
        for scope in RefreshScope::ALL {
            assert_eq!(
                Request::parse(Operation::DesktopRefresh, &json!({"scope":scope.name()})),
                Ok(Request::Refresh { scope })
            );
        }
        for bad in [
            json!({"scope":"explorer-refresh"}),
            json!({"scope":"all"}),
            json!({"scope":"redraw","extra":1}),
            json!({}),
            json!(null),
        ] {
            assert_eq!(
                Request::parse(Operation::DesktopRefresh, &bad),
                Err(Rejection::InvalidPayload)
            );
        }
        assert_eq!(
            Request::parse(Operation::ControllerQuit, &json!({})),
            Ok(Request::Quit)
        );
        assert_eq!(
            Request::parse(Operation::ControllerQuit, &json!({"force":true})),
            Err(Rejection::InvalidPayload)
        );
    }

    #[test]
    fn clients_can_name_only_the_user_pause_reason() {
        let ok = json!({"display_id":"d1","reason":"user"});
        assert!(Request::parse(Operation::WallpaperPause, &ok).is_ok());
        assert!(Request::parse(Operation::WallpaperResume, &json!({"display_id":"d1"})).is_ok());
        for reason in ["session_locked", "power", ""] {
            let bad = json!({"display_id":"d1","reason":reason});
            assert_eq!(
                Request::parse(Operation::WallpaperResume, &bad),
                Err(Rejection::InvalidPayload)
            );
        }
    }

    #[test]
    fn resume_clears_only_the_user_reason_and_refresh_is_bounded() {
        let mut state = CommandState::new(vec!["d1".into()]).unwrap();
        state.packages.insert("p".into());
        let apply = Request::Apply {
            display_id: "d1".into(),
            package_id: "p".into(),
        };
        let envelope = |generation, revision| Envelope {
            protocol_version: crate::PROTOCOL_VERSION,
            session_id: String::new(),
            request_id: "r".into(),
            generation,
            operation: String::new(),
            expected_revision: revision,
            payload: Value::Null,
        };
        state.commit(&apply, &envelope(0, Some(0)), || Ok(()));
        let generation = state.assignment("d1").unwrap().generation;
        let pause = Request::Pause {
            display_id: "d1".into(),
        };
        state.commit(&pause, &envelope(generation, Some(1)), || Ok(()));
        assert!(state.set_system_pause("d1", PauseReason::SessionLocked, true));
        assert!(!state.set_system_pause("d1", PauseReason::SessionLocked, true));
        let resume = Request::Resume {
            display_id: "d1".into(),
        };
        let revision = state.revision();
        state.commit(&resume, &envelope(generation, Some(revision)), || Ok(()));
        let assignment = state.assignment("d1").unwrap();
        assert!(!assignment.pause.contains(PauseReason::User));
        assert!(assignment.pause.contains(PauseReason::SessionLocked));
        assert!(assignment.paused());

        let refresh = Request::Refresh {
            scope: RefreshScope::Redraw,
        };
        let before = state.revision();
        for _ in 0..MAX_PENDING_REFRESHES {
            assert!(matches!(state.control(&refresh), Outcome::Succeeded { .. }));
        }
        assert!(matches!(state.control(&refresh), Outcome::Failed { .. }));
        assert_eq!(state.revision(), before);
        assert_eq!(state.take_refresh(), Some(RefreshScope::Redraw));
        assert!(!state.quit_requested());
        state.control(&Request::Quit);
        assert!(state.quit_requested());
    }

    #[test]
    fn ledger_is_bounded_and_keeps_running_jobs() {
        let mut ledger = JobLedger::default();
        let running = JobRecord {
            operation: Operation::PackageImport,
            state: JobState::Running { percent: 0 },
        };
        let done = JobRecord {
            operation: Operation::PackageImport,
            state: JobState::Failed {
                reason: Failure::Cancelled,
            },
        };
        ledger.set("keep", running).unwrap();
        for n in 1..MAX_JOB_RECORDS {
            ledger.set(&format!("j{n}"), done).unwrap();
        }
        ledger.set("new", done).unwrap();
        assert_eq!(ledger.records.len(), MAX_JOB_RECORDS);
        assert!(ledger.get("keep").is_some());
        assert!(ledger.get("j1").is_none());
    }
}
