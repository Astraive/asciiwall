//! Portable controller/host/media-worker composition model (ARC-003).
//!
//! This is a process-local model of who owns what and how faults are contained. It performs no
//! OS calls: native process launch, pipes and surfaces stay with their platform owners. It encodes
//! the policy of `docs/architecture/process-model-and-ipc.md` so contract tests can enforce it.

use std::time::{Duration, Instant};

use ascii_core::AssignmentId;
use ascii_runtime::{ConcurrencyPermit, ResourceBudget, RuntimeError};

use crate::supervisor::{RestartDecision, RestartPolicy};

/// Proposed grace period before a host whose controller channel was lost safely detaches. A policy
/// default, not measured data.
pub const ORPHAN_HOST_GRACE: Duration = Duration::from_secs(5);

/// A cooperating part of the application.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Component {
    /// Owns persistence, install transactions, policy and child supervision.
    Controller,
    /// Owns user drafts only; never native handles or decode state.
    Ui,
    /// Owns native main-thread surfaces and a GPU device for a compatible adapter group.
    Host,
    /// Restricted process owning untrusted decode state.
    MediaWorker,
}

/// A duty that exactly one component owns.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Responsibility {
    Persistence,
    InstallTransactions,
    Policy,
    Supervision,
    Drafts,
    NativeSurface,
    GpuDeviceGroup,
    DecodeState,
}

impl Responsibility {
    /// Every responsibility, for exhaustive contract checks.
    pub const ALL: [Self; 8] = [
        Self::Persistence,
        Self::InstallTransactions,
        Self::Policy,
        Self::Supervision,
        Self::Drafts,
        Self::NativeSurface,
        Self::GpuDeviceGroup,
        Self::DecodeState,
    ];

    /// The single owning component.
    #[must_use]
    pub const fn owner(self) -> Component {
        match self {
            Self::Persistence | Self::InstallTransactions | Self::Policy | Self::Supervision => {
                Component::Controller
            }
            Self::Drafts => Component::Ui,
            Self::NativeSurface | Self::GpuDeviceGroup => Component::Host,
            Self::DecodeState => Component::MediaWorker,
        }
    }
}

/// Identity of an immutable decoded stream. Equal keys may share one decoder; any difference
/// (source, playback epoch or timing) requires independent decode state.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DecodeKey {
    pub source: u64,
    pub playback_epoch: u64,
    pub frame_period_ns: u64,
    pub start_offset_ns: i64,
}

/// Opaque host process slot (one per compatible adapter/display group, not per monitor).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct HostSlot(pub u32);

/// Why a composition could not be built or recovered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompositionError {
    /// The aggregate decoder budget cannot cover the distinct streams.
    DecodeBudget(RuntimeError),
    /// The same assignment was listed twice.
    DuplicateAssignment,
}

/// Lifecycle of one assignment inside the composition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunState {
    Running,
    /// Decoder gone; the host keeps presenting the last safe frame or poster.
    DecoderLost,
    /// Host gone; a retry is scheduled.
    HostRestarting(Instant),
    /// Retry budget exhausted: only this assignment is disabled.
    Disabled,
    /// Controller channel lost past the grace period; surfaces were safely detached.
    Detached,
}

/// A planned assignment.
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    pub assignment: AssignmentId,
    pub host: HostSlot,
    pub stream: DecodeKey,
}

struct Entry {
    placement: Placement,
    state: RunState,
    policy: RestartPolicy,
    safe_frame_retained: bool,
}

struct Stream {
    key: DecodeKey,
    permit: Option<ConcurrencyPermit>,
}

/// Fleet of assignments with shared decoders under one aggregate budget.
pub struct Composition {
    entries: Vec<Entry>,
    streams: Vec<Stream>,
    budget: ResourceBudget,
    orphan_deadline: Option<Instant>,
}

impl Composition {
    /// Plans decoders: one per distinct [`DecodeKey`], never one per assignment or monitor, each
    /// holding one aggregate decode permit.
    ///
    /// # Errors
    ///
    /// Returns an error for duplicate assignments or when the decode budget is too small.
    pub fn new(
        budget: &ResourceBudget,
        placements: &[Placement],
    ) -> Result<Self, CompositionError> {
        let mut entries: Vec<Entry> = Vec::with_capacity(placements.len());
        let mut streams: Vec<Stream> = Vec::new();
        for placement in placements {
            if entries
                .iter()
                .any(|e| e.placement.assignment == placement.assignment)
            {
                return Err(CompositionError::DuplicateAssignment);
            }
            if !streams.iter().any(|s| s.key == placement.stream) {
                let permit = budget
                    .try_acquire_decode()
                    .map_err(CompositionError::DecodeBudget)?;
                streams.push(Stream {
                    key: placement.stream,
                    permit: Some(permit),
                });
            }
            entries.push(Entry {
                placement: *placement,
                state: RunState::Running,
                policy: RestartPolicy::new(placement.assignment),
                safe_frame_retained: true,
            });
        }
        Ok(Self {
            entries,
            streams,
            budget: budget.clone(),
            orphan_deadline: None,
        })
    }

    /// Number of decoder states (media-worker decode contexts) in the plan.
    #[must_use]
    pub fn decoder_count(&self) -> usize {
        self.streams.len()
    }

    /// Number of distinct host slots in use.
    #[must_use]
    pub fn host_count(&self) -> usize {
        let mut hosts: Vec<HostSlot> = Vec::new();
        for e in &self.entries {
            if !hosts.contains(&e.placement.host) {
                hosts.push(e.placement.host);
            }
        }
        hosts.len()
    }

    /// Current state of an assignment.
    #[must_use]
    pub fn state(&self, id: AssignmentId) -> Option<RunState> {
        self.entry(id).map(|e| e.state)
    }

    /// Whether the assignment still presents its last safe frame or poster.
    #[must_use]
    pub fn safe_frame_retained(&self, id: AssignmentId) -> bool {
        self.entry(id).is_some_and(|e| e.safe_frame_retained)
    }

    fn entry(&self, id: AssignmentId) -> Option<&Entry> {
        self.entries.iter().find(|e| e.placement.assignment == id)
    }

    /// A decoder exited: only assignments sharing that stream are affected, and they keep their
    /// safe frame. The stream's aggregate permit is released until it is restored.
    pub fn decoder_exited(&mut self, key: DecodeKey) -> Vec<AssignmentId> {
        if let Some(stream) = self.streams.iter_mut().find(|s| s.key == key) {
            stream.permit = None;
        }
        let mut affected = Vec::new();
        for e in &mut self.entries {
            if e.placement.stream == key && e.state == RunState::Running {
                e.state = RunState::DecoderLost;
                affected.push(e.placement.assignment);
            }
        }
        affected
    }

    /// Re-acquires the decode permit and resumes the stream's assignments.
    ///
    /// # Errors
    ///
    /// Returns the budget error when the aggregate decode limit is exhausted.
    pub fn decoder_restored(&mut self, key: DecodeKey) -> Result<(), CompositionError> {
        let permit = self
            .budget
            .try_acquire_decode()
            .map_err(CompositionError::DecodeBudget)?;
        if let Some(stream) = self.streams.iter_mut().find(|s| s.key == key) {
            stream.permit = Some(permit);
        }
        for e in &mut self.entries {
            if e.placement.stream == key && e.state == RunState::DecoderLost {
                e.state = RunState::Running;
            }
        }
        Ok(())
    }

    /// A host exited: only its assignments are affected. Each follows its own restart policy;
    /// exhaustion disables that assignment alone.
    pub fn host_exited(&mut self, host: HostSlot, now: Instant) -> Vec<AssignmentId> {
        let mut affected = Vec::new();
        for e in &mut self.entries {
            if e.placement.host != host || e.state == RunState::Detached {
                continue;
            }
            e.state = match e.policy.failed(now) {
                RestartDecision::RetryAt(at) => RunState::HostRestarting(at),
                RestartDecision::Disabled => RunState::Disabled,
            };
            affected.push(e.placement.assignment);
        }
        affected
    }

    /// The controller channel was lost at `now`; hosts must detach after [`ORPHAN_HOST_GRACE`].
    pub fn controller_lost(&mut self, now: Instant) {
        self.orphan_deadline.get_or_insert(now + ORPHAN_HOST_GRACE);
    }

    /// Advances the orphan clock: past the grace period every host surface is detached.
    /// Returns whether the fleet is detached.
    pub fn advance(&mut self, now: Instant) -> bool {
        match self.orphan_deadline {
            Some(deadline) if now >= deadline => {
                for e in &mut self.entries {
                    e.state = RunState::Detached;
                }
                for s in &mut self.streams {
                    s.permit = None;
                }
                true
            }
            _ => false,
        }
    }
}
