//! Global aggregate admission across outputs, transitions, decoders and jobs (PERF-006).
//!
//! One [`BudgetManager`] owns a single ledger for cells, texture and GPU bytes, particles,
//! decoder instances and queues, uploads and concurrent import/export jobs. Every output and
//! worker admits through it, so individually valid requests cannot collectively exceed a hard
//! ceiling. Admission is a pure ledger operation: it happens before any buffer, texture or
//! decoder is created, and a denial leaves all current reservations untouched.
//!
//! A [`Reservation`] is RAII. It is released exactly once: by drop, by [`Reservation::release`],
//! or by [`BudgetManager::invalidate_owner`] (device loss, monitor migration, worker failure).
//! Reservation ids are never reused and every handle carries its owner generation, so a stale
//! completion can neither reclaim nor consume another reservation.
//!
//! Admission never mutates the requested cost: [`Admission`] reports requested, admitted and
//! effective cost; a request that does not fit is denied with a [`DenialReason`] and the caller
//! (or PERF-005) chooses a cheaper preset. Soft overload is reported by
//! [`BudgetManager::pressure`] so quality can degrade gradually; only hard ceilings deny.
//! Platform power policy is an input ([`PowerInput`]), not a lifecycle implementation.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use crate::lock_unpoisoned;

/// Maximum frames a scheduler-owned decoded queue may hold.
pub const MAX_DECODED_FRAMES: u64 = 3;
/// Minimum frames of a scheduler-owned decoded queue.
pub const MIN_DECODED_FRAMES: u64 = 2;
/// Maximum simultaneously admitted presentation states per owner (current plus candidate).
pub const MAX_PRESENTATION_STATES: usize = 2;

/// A budgeted resource class.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Resource {
    /// Character cells across all graphs.
    Cells,
    /// GPU texture bytes.
    TextureBytes,
    /// GPU buffer and history bytes.
    GpuBufferBytes,
    /// CPU-side resource bytes.
    CpuBytes,
    /// Live particles.
    Particles,
    /// Decoder instances.
    DecoderInstances,
    /// Decoded frames queued across decoders.
    DecodedFrames,
    /// In-flight upload bytes.
    UploadBytes,
    /// Concurrent import/export jobs.
    Jobs,
    /// Active outputs.
    Outputs,
}

const ALL: [Resource; 10] = [
    Resource::Cells,
    Resource::TextureBytes,
    Resource::GpuBufferBytes,
    Resource::CpuBytes,
    Resource::Particles,
    Resource::DecoderInstances,
    Resource::DecodedFrames,
    Resource::UploadBytes,
    Resource::Jobs,
    Resource::Outputs,
];

/// Additive resource cost of one owner, graph, transition or job.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ResourceCost {
    /// Character cells.
    pub cells: u64,
    /// Largest texture dimension in pixels (checked against the limit, not summed).
    pub texture_dim: u32,
    /// Texture bytes.
    pub texture_bytes: u64,
    /// GPU buffer and history bytes.
    pub gpu_buffer_bytes: u64,
    /// CPU bytes.
    pub cpu_bytes: u64,
    /// Particles.
    pub particles: u64,
    /// Decoder instances.
    pub decoder_instances: u64,
    /// Decoded queue frames.
    pub decoded_frames: u64,
    /// Upload bytes.
    pub upload_bytes: u64,
    /// Import/export jobs.
    pub jobs: u64,
    /// Outputs.
    pub outputs: u64,
}

impl ResourceCost {
    /// Reads one additive resource.
    #[must_use]
    pub const fn get(&self, resource: Resource) -> u64 {
        match resource {
            Resource::Cells => self.cells,
            Resource::TextureBytes => self.texture_bytes,
            Resource::GpuBufferBytes => self.gpu_buffer_bytes,
            Resource::CpuBytes => self.cpu_bytes,
            Resource::Particles => self.particles,
            Resource::DecoderInstances => self.decoder_instances,
            Resource::DecodedFrames => self.decoded_frames,
            Resource::UploadBytes => self.upload_bytes,
            Resource::Jobs => self.jobs,
            Resource::Outputs => self.outputs,
        }
    }

    fn slot(&mut self, resource: Resource) -> &mut u64 {
        match resource {
            Resource::Cells => &mut self.cells,
            Resource::TextureBytes => &mut self.texture_bytes,
            Resource::GpuBufferBytes => &mut self.gpu_buffer_bytes,
            Resource::CpuBytes => &mut self.cpu_bytes,
            Resource::Particles => &mut self.particles,
            Resource::DecoderInstances => &mut self.decoder_instances,
            Resource::DecodedFrames => &mut self.decoded_frames,
            Resource::UploadBytes => &mut self.upload_bytes,
            Resource::Jobs => &mut self.jobs,
            Resource::Outputs => &mut self.outputs,
        }
    }

    /// Estimates one `width` x `height` texture, rejecting zero and overflowing dimensions
    /// before any allocation.
    pub fn texture(width: u32, height: u32, bytes_per_pixel: u32) -> Result<Self, DenialReason> {
        if width == 0 || height == 0 || bytes_per_pixel == 0 {
            return Err(DenialReason::InvalidDimensions);
        }
        let bytes = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|pixels| pixels.checked_mul(u64::from(bytes_per_pixel)))
            .ok_or(DenialReason::InvalidDimensions)?;
        Ok(Self {
            texture_dim: width.max(height),
            texture_bytes: bytes,
            ..Self::default()
        })
    }

    /// Adds two costs, failing on overflow instead of wrapping.
    pub fn checked_add(&self, other: &Self) -> Result<Self, DenialReason> {
        let mut out = *self;
        out.texture_dim = self.texture_dim.max(other.texture_dim);
        for resource in ALL {
            let sum = self
                .get(resource)
                .checked_add(other.get(resource))
                .ok_or(DenialReason::Overflow)?;
            *out.slot(resource) = sum;
        }
        Ok(out)
    }

    fn sub(&mut self, other: &Self) {
        for resource in ALL {
            let value = self.get(resource).saturating_sub(other.get(resource));
            *self.slot(resource) = value;
        }
    }
}

/// A cost estimate; unknown costs are never admitted optimistically.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CostEstimate {
    /// A known (measured or estimated) cost.
    Known(ResourceCost),
    /// No estimate exists; admission is denied.
    Unknown,
}

/// Identity of an output, job or worker whose reservations share a lifecycle generation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct OwnerId(pub u64);

/// Decoder sharing identity. Streams share only if every field is identical.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DecoderKey {
    /// Source content hash.
    pub source_hash: u64,
    /// Timeline identity (synchronized streams only).
    pub timeline: u64,
    /// Decode settings hash.
    pub settings: u64,
    /// Physical device.
    pub device: u64,
}

/// Atlas reuse identity; atlases are never shared across physical GPUs.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct AtlasKey {
    /// Atlas content/config hash.
    pub atlas_hash: u64,
    /// Physical device.
    pub device: u64,
}

/// A resource shared by several reservations and charged once.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SharedKey {
    /// A shared decoder.
    Decoder(DecoderKey),
    /// A shared atlas.
    Atlas(AtlasKey),
}

/// Platform power policy input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PowerInput {
    /// Full activity allowed.
    Normal,
    /// Static or paused output: no decode, simulation, upload or job work may be admitted.
    Static,
}

/// Hard ceilings and soft thresholds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdmissionLimits {
    /// Hard ceilings per additive resource.
    pub ceilings: ResourceCost,
    /// Largest texture dimension.
    pub max_texture_dim: u32,
    /// Soft threshold as a percentage (1..=100) of each ceiling.
    pub soft_percent: u8,
    /// Texture dimension at or above which a dual-scene transition warns.
    pub high_res_warn_dim: u32,
}

impl AdmissionLimits {
    /// Validates limits.
    pub fn new(
        ceilings: ResourceCost,
        max_texture_dim: u32,
        soft_percent: u8,
        high_res_warn_dim: u32,
    ) -> Result<Self, DenialReason> {
        if soft_percent == 0
            || soft_percent > 100
            || max_texture_dim == 0
            || ceilings.decoded_frames
                > ceilings
                    .decoder_instances
                    .saturating_mul(MAX_DECODED_FRAMES)
        {
            return Err(DenialReason::InvalidLimits);
        }
        Ok(Self {
            ceilings,
            max_texture_dim,
            soft_percent,
            high_res_warn_dim,
        })
    }
}

/// Why admission was denied. Denial never mutates the request or existing reservations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DenialReason {
    /// The estimate is unknown.
    UnknownCost,
    /// Zero or overflowing dimensions.
    InvalidDimensions,
    /// A size calculation overflowed.
    Overflow,
    /// A texture dimension exceeds the limit.
    TextureDimension {
        /// Requested dimension.
        requested: u32,
        /// Limit.
        max: u32,
    },
    /// A decoded queue is outside the two/three-frame contract.
    QueueLength,
    /// Admitting would exceed a hard ceiling.
    OverCeiling {
        /// Exceeded resource.
        resource: Resource,
        /// Total that would result.
        would_use: u64,
        /// Ceiling.
        ceiling: u64,
    },
    /// A second candidate transition would exceed two presentation states.
    TooManyPresentationStates,
    /// The base reservation is stale, released or belongs to another owner.
    StaleBase,
    /// Power policy forbids decode, simulation, upload and job work.
    PowerPolicy,
    /// Limits were invalid.
    InvalidLimits,
}

/// A denied admission with requested cost; deny means choose a cheaper preset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Denial {
    /// Reason.
    pub reason: DenialReason,
    /// Cost requested (including unshared shared entries), if estimable.
    pub requested: Option<ResourceCost>,
}

/// Non-fatal warning attached to an admitted transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmissionWarning {
    /// High-resolution dual-scene transition; both graphs and temporaries are charged.
    HighResolutionDualScene,
}

/// Result of a successful admission. `admitted` always equals `requested`: no silent mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Admission {
    /// Reservation id.
    pub id: u64,
    /// Cost requested.
    pub requested: ResourceCost,
    /// Cost actually newly charged (shared entries already resident are not charged again).
    pub admitted: ResourceCost,
    /// Cost currently effective (runtime actual if recorded, else admitted).
    pub effective: ResourceCost,
    /// Optional warning.
    pub warning: Option<AdmissionWarning>,
}

/// Pressure above the soft threshold of one resource; input to gradual quality (PERF-005).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pressure {
    /// Resource.
    pub resource: Resource,
    /// Current use.
    pub used: u64,
    /// Soft threshold.
    pub soft_limit: u64,
}

/// Point-in-time ledger view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LedgerSnapshot {
    /// Current charged totals.
    pub totals: ResourceCost,
    /// Highest totals ever charged.
    pub peak: ResourceCost,
    /// Live reservations.
    pub reservations: usize,
    /// Live shared entries (decoders and atlases).
    pub shared_entries: usize,
    /// Denials issued.
    pub denials: u64,
}

/// Shared resource request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SharedRequest {
    /// Sharing identity.
    pub key: SharedKey,
    /// Cost charged to the first holder only.
    pub cost: ResourceCost,
}

#[derive(Debug)]
struct Entry {
    owner: OwnerId,
    generation: u64,
    private: ResourceCost,
    shared: Vec<SharedKey>,
    transition: bool,
    actual: Option<ResourceCost>,
}

#[derive(Debug)]
struct SharedEntry {
    refs: usize,
    cost: ResourceCost,
}

#[derive(Debug)]
struct State {
    limits: AdmissionLimits,
    totals: ResourceCost,
    peak: ResourceCost,
    next_id: u64,
    generations: HashMap<OwnerId, u64>,
    entries: HashMap<u64, Entry>,
    shared: HashMap<SharedKey, SharedEntry>,
    power: PowerInput,
    denials: u64,
}

/// Cloneable global budget manager; clones share one ledger.
#[derive(Clone, Debug)]
pub struct BudgetManager {
    state: Arc<Mutex<State>>,
}

/// RAII reservation, released exactly once.
#[derive(Debug)]
pub struct Reservation {
    manager: BudgetManager,
    id: u64,
    owner: OwnerId,
    generation: u64,
}

fn validate(cost: &ResourceCost, limits: &AdmissionLimits) -> Result<(), DenialReason> {
    if cost.texture_dim > limits.max_texture_dim {
        return Err(DenialReason::TextureDimension {
            requested: cost.texture_dim,
            max: limits.max_texture_dim,
        });
    }
    if cost.texture_bytes > 0 && cost.texture_dim == 0 {
        return Err(DenialReason::InvalidDimensions);
    }
    let frames = cost.decoded_frames;
    let decoders = cost.decoder_instances;
    let over = decoders
        .checked_mul(MAX_DECODED_FRAMES)
        .is_none_or(|max| frames > max);
    let under = decoders
        .checked_mul(MIN_DECODED_FRAMES)
        .is_none_or(|min| frames < min);
    if over || (decoders > 0 && under) {
        return Err(DenialReason::QueueLength);
    }
    Ok(())
}

impl BudgetManager {
    /// Creates a manager with validated limits.
    #[must_use]
    pub fn new(limits: AdmissionLimits) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                limits,
                totals: ResourceCost::default(),
                peak: ResourceCost::default(),
                next_id: 1,
                generations: HashMap::new(),
                entries: HashMap::new(),
                shared: HashMap::new(),
                power: PowerInput::Normal,
                denials: 0,
            })),
        }
    }

    /// Sets the platform power input. It only gates new admission; it does not release anything.
    pub fn set_power(&self, power: PowerInput) {
        lock_unpoisoned(&self.state).power = power;
    }

    /// Admits an output, job or graph. Nothing is allocated by this call; on `Err` the ledger
    /// is unchanged.
    pub fn admit(
        &self,
        owner: OwnerId,
        cost: CostEstimate,
        shared: &[SharedRequest],
    ) -> Result<(Reservation, Admission), Denial> {
        self.admit_inner(owner, cost, shared, false, None)
    }

    /// Admits a candidate presentation state over `base` (the current state, already charged).
    /// The candidate's full graph plus temporaries must be in `cost`; at most one candidate
    /// per owner may be live (two presentation states total).
    pub fn admit_transition(
        &self,
        base: &Reservation,
        cost: CostEstimate,
        shared: &[SharedRequest],
    ) -> Result<(Reservation, Admission), Denial> {
        self.admit_inner(base.owner, cost, shared, true, Some(base))
    }

    fn admit_inner(
        &self,
        owner: OwnerId,
        cost: CostEstimate,
        shared: &[SharedRequest],
        transition: bool,
        base: Option<&Reservation>,
    ) -> Result<(Reservation, Admission), Denial> {
        let mut state = lock_unpoisoned(&self.state);
        let deny = |state: &mut State, reason, requested| {
            state.denials += 1;
            Err(Denial { reason, requested })
        };
        let CostEstimate::Known(cost) = cost else {
            return deny(&mut state, DenialReason::UnknownCost, None);
        };
        let generation = state.generations.get(&owner).copied().unwrap_or(0);
        if let Some(base) = base {
            let current = base.owner == owner
                && base.generation == generation
                && state.entries.get(&base.id).is_some_and(|e| !e.transition);
            if !current || !Arc::ptr_eq(&base.manager.state, &self.state) {
                return deny(&mut state, DenialReason::StaleBase, Some(cost));
            }
            let live = state
                .entries
                .values()
                .filter(|e| e.owner == owner && e.transition)
                .count();
            if live + 1 >= MAX_PRESENTATION_STATES {
                return deny(
                    &mut state,
                    DenialReason::TooManyPresentationStates,
                    Some(cost),
                );
            }
        }
        // Compute the incremental charge: private cost plus shared entries not yet resident.
        let mut seen = HashSet::new();
        let mut incremental = cost;
        let mut unique = Vec::new();
        let mut requested = cost;
        let mut result = validate(&cost, &state.limits);
        for request in shared {
            if result.is_ok() {
                result = validate(&request.cost, &state.limits);
            }
            if !seen.insert(request.key) {
                continue;
            }
            unique.push(*request);
            requested = match requested.checked_add(&request.cost) {
                Ok(sum) => sum,
                Err(reason) => return deny(&mut state, reason, Some(cost)),
            };
            if !state.shared.contains_key(&request.key) {
                incremental = match incremental.checked_add(&request.cost) {
                    Ok(sum) => sum,
                    Err(reason) => return deny(&mut state, reason, Some(cost)),
                };
            }
        }
        if let Err(reason) = result {
            return deny(&mut state, reason, Some(requested));
        }
        if state.power == PowerInput::Static
            && (incremental.decoder_instances
                | incremental.decoded_frames
                | incremental.particles
                | incremental.upload_bytes
                | incremental.jobs)
                != 0
        {
            return deny(&mut state, DenialReason::PowerPolicy, Some(requested));
        }
        let next = match state.totals.checked_add(&incremental) {
            Ok(next) => ResourceCost {
                texture_dim: 0,
                ..next
            },
            Err(reason) => return deny(&mut state, reason, Some(requested)),
        };
        for resource in ALL {
            let ceiling = state.limits.ceilings.get(resource);
            if next.get(resource) > ceiling {
                let reason = DenialReason::OverCeiling {
                    resource,
                    would_use: next.get(resource),
                    ceiling,
                };
                return deny(&mut state, reason, Some(requested));
            }
        }
        // Commit: infallible from here.
        state.totals = next;
        state.peak = max_cost(&state.peak, &next);
        for request in &unique {
            state
                .shared
                .entry(request.key)
                .and_modify(|entry| entry.refs += 1)
                .or_insert(SharedEntry {
                    refs: 1,
                    cost: request.cost,
                });
        }
        let id = state.next_id;
        state.next_id += 1;
        state.entries.insert(
            id,
            Entry {
                owner,
                generation,
                private: cost,
                shared: unique.iter().map(|r| r.key).collect(),
                transition,
                actual: None,
            },
        );
        let warning = (transition && cost.texture_dim >= state.limits.high_res_warn_dim)
            .then_some(AdmissionWarning::HighResolutionDualScene);
        drop(state);
        Ok((
            Reservation {
                manager: self.clone(),
                id,
                owner,
                generation,
            },
            Admission {
                id,
                requested,
                admitted: incremental,
                effective: incremental,
                warning,
            },
        ))
    }

    /// Invalidates every reservation of `owner` (device loss, monitor migration, worker
    /// failure) and bumps its generation. Existing handles become stale no-ops.
    pub fn invalidate_owner(&self, owner: OwnerId) {
        let mut state = lock_unpoisoned(&self.state);
        *state.generations.entry(owner).or_insert(0) += 1;
        let ids: Vec<u64> = state
            .entries
            .iter()
            .filter(|(_, entry)| entry.owner == owner)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            release_id(&mut state, id);
        }
    }

    /// Returns total charged usage and counters.
    #[must_use]
    pub fn snapshot(&self) -> LedgerSnapshot {
        let state = lock_unpoisoned(&self.state);
        LedgerSnapshot {
            totals: state.totals,
            peak: state.peak,
            reservations: state.entries.len(),
            shared_entries: state.shared.len(),
            denials: state.denials,
        }
    }

    /// Resources whose use exceeds the soft threshold; hard overload is impossible by admission.
    #[must_use]
    pub fn pressure(&self) -> Vec<Pressure> {
        let state = lock_unpoisoned(&self.state);
        ALL.into_iter()
            .filter_map(|resource| {
                let ceiling = u128::from(state.limits.ceilings.get(resource));
                let soft = u64::try_from(ceiling * u128::from(state.limits.soft_percent) / 100)
                    .unwrap_or(u64::MAX);
                let used = state.totals.get(resource);
                (used > soft).then_some(Pressure {
                    resource,
                    used,
                    soft_limit: soft,
                })
            })
            .collect()
    }

    /// Sum of recorded runtime actual costs (falling back to admitted private cost), for PERF-005.
    #[must_use]
    pub fn effective_total(&self) -> ResourceCost {
        let state = lock_unpoisoned(&self.state);
        let mut total = ResourceCost::default();
        for entry in state.entries.values() {
            total = total
                .checked_add(&entry.actual.unwrap_or(entry.private))
                .unwrap_or(total);
        }
        total
    }
}

fn max_cost(a: &ResourceCost, b: &ResourceCost) -> ResourceCost {
    let mut out = *a;
    out.texture_dim = a.texture_dim.max(b.texture_dim);
    for resource in ALL {
        *out.slot(resource) = a.get(resource).max(b.get(resource));
    }
    out
}

fn unref_shared(state: &mut State, key: &SharedKey) {
    let last = state.shared.get_mut(key).is_some_and(|shared| {
        shared.refs -= 1;
        shared.refs == 0
    });
    if last && let Some(shared) = state.shared.remove(key) {
        state.totals.sub(&shared.cost);
    }
}

fn release_id(state: &mut State, id: u64) -> bool {
    let Some(entry) = state.entries.remove(&id) else {
        return false;
    };
    state.totals.sub(&entry.private);
    for key in entry.shared {
        unref_shared(state, &key);
    }
    true
}

impl Reservation {
    /// Reservation id.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Whether this handle is still live and of the current owner generation. Completions of
    /// stale handles must be discarded.
    #[must_use]
    pub fn is_current(&self) -> bool {
        let state = lock_unpoisoned(&self.manager.state);
        state.generations.get(&self.owner).copied().unwrap_or(0) == self.generation
            && state.entries.contains_key(&self.id)
    }

    /// Records runtime actual cost for PERF-005. Returns false for a stale handle.
    pub fn record_actual(&self, actual: ResourceCost) -> bool {
        let mut state = lock_unpoisoned(&self.manager.state);
        match state.entries.get_mut(&self.id) {
            Some(entry) if entry.generation == self.generation => {
                entry.actual = Some(actual);
                true
            }
            _ => false,
        }
    }

    /// Atomically resizes the private charge. Growth that does not fit is denied and leaves the
    /// existing charge intact; shrinking always succeeds.
    pub fn resize(&mut self, cost: CostEstimate) -> Result<(), Denial> {
        let mut state = lock_unpoisoned(&self.manager.state);
        let deny = |state: &mut State, reason, requested| {
            state.denials += 1;
            Err(Denial { reason, requested })
        };
        let CostEstimate::Known(cost) = cost else {
            return deny(&mut state, DenialReason::UnknownCost, None);
        };
        let live = state
            .entries
            .get(&self.id)
            .is_some_and(|e| e.generation == self.generation);
        if !live {
            return deny(&mut state, DenialReason::StaleBase, Some(cost));
        }
        if let Err(reason) = validate(&cost, &state.limits) {
            return deny(&mut state, reason, Some(cost));
        }
        let old = state.entries[&self.id].private;
        let mut base = state.totals;
        base.sub(&old);
        let next = match base.checked_add(&cost) {
            Ok(next) => ResourceCost {
                texture_dim: 0,
                ..next
            },
            Err(reason) => return deny(&mut state, reason, Some(cost)),
        };
        for resource in ALL {
            let ceiling = state.limits.ceilings.get(resource);
            if next.get(resource) > ceiling && cost.get(resource) > old.get(resource) {
                let reason = DenialReason::OverCeiling {
                    resource,
                    would_use: next.get(resource),
                    ceiling,
                };
                return deny(&mut state, reason, Some(cost));
            }
        }
        state.totals = next;
        state.peak = max_cost(&state.peak, &next);
        if let Some(entry) = state.entries.get_mut(&self.id) {
            entry.private = cost;
        }
        Ok(())
    }

    /// Keeps only necessary resident resources (cells, textures, buffers, CPU bytes, output) of a
    /// static or paused workload: decoders, queues, particles, uploads and jobs are released.
    pub fn retain_static(&mut self) -> bool {
        let mut state = lock_unpoisoned(&self.manager.state);
        let Some(entry) = state.entries.get(&self.id) else {
            return false;
        };
        if entry.generation != self.generation {
            return false;
        }
        let old = entry.private;
        let mut kept = old;
        kept.decoder_instances = 0;
        kept.decoded_frames = 0;
        kept.particles = 0;
        kept.upload_bytes = 0;
        kept.jobs = 0;
        let mut released = old;
        released.sub(&kept);
        state.totals.sub(&released);
        let decoder_keys: Vec<SharedKey> = state.entries[&self.id]
            .shared
            .iter()
            .copied()
            .filter(|key| matches!(key, SharedKey::Decoder(_)))
            .collect();
        for key in &decoder_keys {
            unref_shared(&mut state, key);
        }
        if let Some(entry) = state.entries.get_mut(&self.id) {
            entry.private = kept;
            entry.shared.retain(|key| !decoder_keys.contains(key));
        }
        true
    }

    /// Releases now; a stale or already released handle is a no-op. Returns whether this call
    /// released a charge.
    pub fn release(self) -> bool {
        self.release_inner()
    }

    fn release_inner(&self) -> bool {
        let mut state = lock_unpoisoned(&self.manager.state);
        let live = state
            .entries
            .get(&self.id)
            .is_some_and(|e| e.generation == self.generation);
        live && release_id(&mut state, self.id)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.release_inner();
    }
}
