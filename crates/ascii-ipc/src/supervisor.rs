use std::time::{Duration, Instant};

use ascii_core::AssignmentId;

const WINDOW: Duration = Duration::from_secs(5 * 60);
const MAX_RETRIES: usize = 3;
const INITIAL_BACKOFF: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestartDecision {
    RetryAt(Instant),
    Disabled,
}

/// Proposed default, not reliability data. Keep one policy per assignment; exhaustion does not
/// stop other assignments. Start and retry decisions must be serialized by the owning controller.
pub struct RestartPolicy {
    assignment: AssignmentId,
    attempts: [Option<Instant>; MAX_RETRIES],
    decision: Option<RestartDecision>,
}

impl RestartPolicy {
    #[must_use]
    pub const fn new(assignment: AssignmentId) -> Self {
        Self {
            assignment,
            attempts: [None; MAX_RETRIES],
            decision: None,
        }
    }

    #[must_use]
    pub const fn assignment(&self) -> AssignmentId {
        self.assignment
    }

    /// Reports an owned host crash (or failed restart). Duplicate failure notifications while
    /// waiting cannot program another retry or defer an existing retry.
    pub fn failed(&mut self, now: Instant) -> RestartDecision {
        if let Some(decision) = self.decision {
            return decision;
        }
        self.expire(now);
        let count = self.attempts.iter().flatten().count();
        let decision = if count == MAX_RETRIES {
            RestartDecision::Disabled
        } else {
            now.checked_add(INITIAL_BACKOFF * (1 << count))
                .map_or(RestartDecision::Disabled, RestartDecision::RetryAt)
        };
        self.decision = Some(decision);
        decision
    }

    /// Consumes a single due retry permit before attempting the (possibly failing) native launch.
    pub fn take_retry(&mut self, now: Instant) -> bool {
        let Some(RestartDecision::RetryAt(due)) = self.decision else {
            return false;
        };
        if now < due {
            return false;
        }
        self.expire(now);
        let Some(slot) = self.attempts.iter_mut().find(|slot| slot.is_none()) else {
            self.decision = Some(RestartDecision::Disabled);
            return false;
        };
        *slot = Some(now);
        self.decision = None;
        true
    }

    fn expire(&mut self, now: Instant) {
        for attempt in &mut self.attempts {
            if attempt.is_some_and(|time| now.saturating_duration_since(time) >= WINDOW) {
                *attempt = None;
            }
        }
    }
}

/// Most assignments one controller supervises.
pub const MAX_SUPERVISED_HOSTS: usize = 64;

/// Supervision state of one assignment's owned host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostState {
    /// Registered or due for a retry; the owner may launch exactly one host and attach it.
    AwaitingLaunch,
    /// One live host connection.
    Connected,
    /// The previous connection failed; a retry is programmed for this instant.
    Backoff(Instant),
    /// The circuit breaker opened for this assignment only.
    Disabled,
}

/// Proof of one specific host connection. Its connection generation is never reused, so a
/// ticket or descriptor from a replaced, crashed or retired host cannot act on a newer one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostTicket {
    assignment: AssignmentId,
    connection: u64,
}

impl HostTicket {
    #[must_use]
    pub const fn assignment(self) -> AssignmentId {
        self.assignment
    }

    /// Connection generation; also the generation of every frame descriptor it may publish.
    #[must_use]
    pub const fn connection(self) -> u64 {
        self.connection
    }
}

/// Controller-approved shared-slot layout for one host connection.
#[derive(Clone, Copy, Debug)]
pub struct ApprovedLayout {
    pub slot_count: usize,
    pub slot_bytes: usize,
    pub mapped_len: usize,
    pub timestamps: crate::FrameTimestampRange,
}

#[derive(Debug)]
pub enum HostError {
    UnknownAssignment,
    TooManyHosts,
    AlreadyConnected,
    NotDue,
    Disabled,
    StaleConnection,
    Frame(crate::FrameError),
}

struct HostEntry {
    policy: RestartPolicy,
    state: HostState,
    /// Current connection generation and, for a frame-routed host, its slot table. An in-process
    /// presenter (see [`HostSupervisor::attach_local`]) has a generation but no shared slots.
    connection: Option<(u64, Option<crate::FrameSlots>)>,
}

/// Per-assignment host supervision: connection generations, mapped slot ownership and the
/// restart circuit breaker. Process launch and OS handles stay with the owner (e.g.
/// `ControllerPipe::spawn_host`); this records which connection is current.
pub struct HostSupervisor {
    entries: std::collections::HashMap<AssignmentId, HostEntry>,
    next_connection: u64,
}

impl Default for HostSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl HostSupervisor {
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            next_connection: 1,
        }
    }

    /// Registers a new assignment awaiting its single host launch.
    pub fn register(&mut self, assignment: AssignmentId) -> Result<(), HostError> {
        if self.entries.contains_key(&assignment) {
            return Err(HostError::AlreadyConnected);
        }
        if self.entries.len() >= MAX_SUPERVISED_HOSTS {
            return Err(HostError::TooManyHosts);
        }
        self.entries.insert(
            assignment,
            HostEntry {
                policy: RestartPolicy::new(assignment),
                state: HostState::AwaitingLaunch,
                connection: None,
            },
        );
        Ok(())
    }

    #[must_use]
    pub fn state(&self, assignment: AssignmentId) -> Option<HostState> {
        self.entries.get(&assignment).map(|entry| entry.state)
    }

    /// Number of live host connections.
    #[must_use]
    pub fn host_count(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| entry.connection.is_some())
            .count()
    }

    /// Assignments whose host should be launched now. Consumes each due retry permit once.
    pub fn due_launches(&mut self, now: Instant) -> Vec<AssignmentId> {
        let mut due = Vec::new();
        for (id, entry) in &mut self.entries {
            if let HostState::Backoff(at) = entry.state
                && now >= at
            {
                if entry.policy.take_retry(now) {
                    entry.state = HostState::AwaitingLaunch;
                } else if entry.policy.failed(now) == RestartDecision::Disabled {
                    entry.state = HostState::Disabled;
                }
            }
            if entry.state == HostState::AwaitingLaunch {
                due.push(*id);
            }
        }
        due
    }

    /// Records the one launched host for an assignment awaiting launch, with a fresh connection
    /// generation and an empty, controller-approved slot table.
    pub fn attach(
        &mut self,
        assignment: AssignmentId,
        layout: ApprovedLayout,
    ) -> Result<HostTicket, HostError> {
        let entry = self
            .entries
            .get_mut(&assignment)
            .ok_or(HostError::UnknownAssignment)?;
        match entry.state {
            HostState::AwaitingLaunch => {}
            HostState::Connected => return Err(HostError::AlreadyConnected),
            HostState::Backoff(_) => return Err(HostError::NotDue),
            HostState::Disabled => return Err(HostError::Disabled),
        }
        let connection = self.next_connection;
        let slots = crate::FrameSlots::new(
            connection,
            connection,
            layout.slot_count,
            layout.slot_bytes,
            layout.mapped_len,
            layout.timestamps,
        )
        .map_err(HostError::Frame)?;
        self.next_connection += 1;
        entry.connection = Some((connection, Some(slots)));
        entry.state = HostState::Connected;
        Ok(HostTicket {
            assignment,
            connection,
        })
    }

    /// Records an in-process presenter surface for an assignment awaiting launch: a fresh
    /// connection generation with no shared slot table. Failure, retry and the circuit breaker
    /// are exactly those of a frame-routed host.
    pub fn attach_local(&mut self, assignment: AssignmentId) -> Result<HostTicket, HostError> {
        let entry = self
            .entries
            .get_mut(&assignment)
            .ok_or(HostError::UnknownAssignment)?;
        match entry.state {
            HostState::AwaitingLaunch => {}
            HostState::Connected => return Err(HostError::AlreadyConnected),
            HostState::Backoff(_) => return Err(HostError::NotDue),
            HostState::Disabled => return Err(HostError::Disabled),
        }
        let connection = self.next_connection;
        self.next_connection += 1;
        entry.connection = Some((connection, None));
        entry.state = HostState::Connected;
        Ok(HostTicket {
            assignment,
            connection,
        })
    }

    /// A launch attempt failed before a connection existed.
    pub fn launch_failed(
        &mut self,
        assignment: AssignmentId,
        now: Instant,
    ) -> Result<RestartDecision, HostError> {
        let entry = self
            .entries
            .get_mut(&assignment)
            .ok_or(HostError::UnknownAssignment)?;
        if entry.state != HostState::AwaitingLaunch {
            return Err(HostError::StaleConnection);
        }
        Ok(Self::fail(entry, now))
    }

    /// The host behind `ticket` exited or its channel broke. Invalidates the connection
    /// generation, releases every mapped slot and programs this assignment's retry. A stale
    /// ticket changes nothing.
    pub fn disconnected(
        &mut self,
        ticket: HostTicket,
        now: Instant,
    ) -> Result<RestartDecision, HostError> {
        let entry = self.current(ticket)?;
        if let Some((_, Some(mut slots))) = entry.connection.take() {
            slots.disconnect();
        }
        Ok(Self::fail(entry, now))
    }

    /// Validates a frame descriptor against the current connection and the approved layout
    /// before it is dispatched to presentation.
    pub fn admit(
        &mut self,
        ticket: HostTicket,
        descriptor: ascii_runtime::FrameDescriptor,
    ) -> Result<(), HostError> {
        self.slots(ticket)?
            .publish(descriptor)
            .map_err(HostError::Frame)
    }

    /// The current connection's slot table, for consume/release after admission.
    pub fn slots(&mut self, ticket: HostTicket) -> Result<&mut crate::FrameSlots, HostError> {
        match &mut self.current(ticket)?.connection {
            Some((_, Some(slots))) => Ok(slots),
            _ => Err(HostError::StaleConnection),
        }
    }

    /// Removes an assignment (stop or replacement), releasing its slots. Returns whether a live
    /// connection was released; the owner then retires the host process itself.
    pub fn retire(&mut self, assignment: AssignmentId) -> bool {
        self.entries
            .remove(&assignment)
            .and_then(|entry| entry.connection)
            .map(|(_, slots)| {
                if let Some(mut slots) = slots {
                    slots.disconnect();
                }
            })
            .is_some()
    }

    fn current(&mut self, ticket: HostTicket) -> Result<&mut HostEntry, HostError> {
        self.entries
            .get_mut(&ticket.assignment)
            .filter(|entry| {
                entry
                    .connection
                    .as_ref()
                    .is_some_and(|(connection, _)| *connection == ticket.connection)
            })
            .ok_or(HostError::StaleConnection)
    }

    fn fail(entry: &mut HostEntry, now: Instant) -> RestartDecision {
        let decision = entry.policy.failed(now);
        entry.state = match decision {
            RestartDecision::RetryAt(at) => HostState::Backoff(at),
            RestartDecision::Disabled => HostState::Disabled,
        };
        decision
    }
}
