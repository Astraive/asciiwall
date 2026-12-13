//! Portable media/simulation scheduler: bounded queues, generations, and aggregate ownership.
//!
//! [`Scheduler::tick`] is a deterministic state machine. It performs no I/O, spawns no threads,
//! and never decodes or converts anything itself: callers feed it the desired streams, the
//! topology epoch, and worker completions through [`RuntimeInputs`], and execute the returned
//! [`RuntimeActions`]. Work is only requested after every shared [`ResourceBudget`] permit it
//! needs has been acquired, so an exhausted budget is backpressure (no action) rather than error.
//!
//! * Decoded frames wait in one queue per decoder group, never deeper than
//!   [`MAX_QUEUE_DEPTH`]. In-flight decodes count toward that depth, so decoder advance is
//!   limited by backpressure and compressed reference packets are never discarded here.
//! * Each retained frame, each in-flight decode, each conversion (its scratch plus its frame
//!   copy), each consumer's presented frame, and each temporary transition holds a
//!   [`MemoryPermit`]; totals are therefore aggregate across displays and transitions.
//! * Only the newest due frame is converted; older queued frames are discarded as obsolete.
//!   A conversion older than the already presented frame is dropped, never presented.
//! * Source, seek, settings, and topology changes advance generations. Work from a previous
//!   generation is cancelled; its permits stay charged until the worker acknowledges (any
//!   completion or failure for the ticket) because the worker may still touch the memory. A late
//!   completion is dropped and never publishes.
//! * One decoder group is shared only by streams with an identical source, timeline, seek epoch,
//!   rate, and content class. Pause/resume is a content-class change: the caller supplies the
//!   position in `start_us`, and the stream's generation does not advance.
//! * Seek advances generations, cancels pending work, and emits `ResetHistory`. Looping (see
//!   [`LoopPolicy`]) waits for the decoder's `DecodeEof`, drains the delayed tail, then rewinds
//!   the clock to the group's start with fresh history; at most one restart per tick.
//!   [`Scheduler::request_loop_crossfade`] reserves two prepared segments all-or-nothing.
//! * Elapsed time is clamped to `max_catch_up_ns`; an excess gap (suspend) freezes media clocks at
//!   their last-tick position, and simulation streams run at most `max_simulation_steps` steps.
//!   Paused and static streams decode and convert at most once per generation, then stay idle.

use crate::clock::{MediaClock, MonoTime, PlaybackRate};
use crate::pause::ResumeClock;
use crate::{ConcurrencyPermit, MemoryPermit, MemoryUsage, ResourceBudget, RuntimeError};
use ascii_core::Generation;
use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};

/// Hard ceiling on decoded frames retained or in flight per decoder group.
pub const MAX_QUEUE_DEPTH: usize = 3;

/// Caller-owned identity of one consumer (display, export, or preview).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StreamId(pub u32);

/// Scheduler-issued identity of one decoder group.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DecoderId(pub u64);

/// Scheduler-issued identity of one decode or conversion job.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WorkId(pub u64);

/// What one stream needs from the scheduler.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamContent {
    /// Continuous video playback.
    Playing,
    /// Frozen at `start_us`; one frame is decoded and converted, then the stream idles.
    Paused,
    /// A still image or other single-frame source; one decode and conversion, then idle.
    Static,
    /// A fixed-step procedural simulation with no decoder.
    Simulation {
        /// Fixed simulation step in nanoseconds.
        step_ns: NonZeroU64,
    },
}

impl StreamContent {
    const fn class(self) -> u8 {
        match self {
            Self::Playing => 0,
            Self::Paused => 1,
            Self::Static => 2,
            Self::Simulation { .. } => 3,
        }
    }
}

const PLAYING_CLASS: u8 = 0;

/// Desired state of one stream. Changing `source`, `seek_epoch`, or `settings_epoch` advances
/// that stream's generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamSpec {
    /// Caller identity; duplicate ids in one input keep the first spec.
    pub stream: StreamId,
    /// Opaque source identity.
    pub source: u64,
    /// Caller-declared synchronized timeline; only equal timelines may share a decoder.
    pub timeline: u64,
    /// Incremented by the caller for every seek.
    pub seek_epoch: u64,
    /// Media position (microseconds, non-negative) at which a new decoder group starts.
    pub start_us: i64,
    /// Playback rate.
    pub rate: PlaybackRate,
    /// Incremented by the caller for every conversion/settings change.
    pub settings_epoch: u64,
    /// Content class.
    pub content: StreamContent,
    /// Memory of one decoded frame (queued, in flight, or retained by this consumer).
    pub frame_cost: MemoryUsage,
    /// Conversion scratch memory charged while a conversion is in flight.
    pub scratch_cost: MemoryUsage,
    /// Extra memory held while a transition to a candidate scene is staged.
    pub transition_cost: Option<MemoryUsage>,
}

/// Worker acknowledgements delivered to the scheduler.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeEvent {
    /// A decode finished with a frame at `pts_us`.
    DecodeComplete {
        /// Ticket from [`RuntimeAction::Decode`].
        ticket: WorkId,
        /// Scheduled presentation timestamp of the decoded frame.
        pts_us: i64,
    },
    /// A decode failed; the group's streams are failed.
    DecodeFailed {
        /// Ticket from [`RuntimeAction::Decode`].
        ticket: WorkId,
    },
    /// The decode reached end of stream; the decoder has drained and `end_us` is the end of the
    /// final frame (its PTS plus a positive normalized duration, see [`frame_end_us`]).
    DecodeEof {
        /// Ticket from [`RuntimeAction::Decode`].
        ticket: WorkId,
        /// End of the last frame of one play, in microseconds.
        end_us: i64,
    },
    /// A conversion finished.
    ConvertComplete {
        /// Ticket from [`RuntimeAction::Convert`].
        ticket: WorkId,
    },
    /// A conversion failed; its stream is failed.
    ConvertFailed {
        /// Ticket from [`RuntimeAction::Convert`].
        ticket: WorkId,
    },
}

/// Everything one tick consumes.
#[derive(Clone, Debug, Default)]
pub struct RuntimeInputs {
    /// Output-topology epoch; any change invalidates every stream.
    pub topology_epoch: u64,
    /// The complete desired stream set. Streams not listed are released.
    pub streams: Vec<StreamSpec>,
    /// Worker acknowledgements since the previous tick.
    pub events: Vec<RuntimeEvent>,
}

/// One instruction for the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeAction {
    /// Decode the next frame for a decoder group. `seek_us` is set on a group's first decode.
    Decode {
        /// Decoder group.
        decoder: DecoderId,
        /// Ticket to acknowledge.
        ticket: WorkId,
        /// Group generation the work belongs to.
        generation: Generation,
        /// Position to seek to before decoding, for the first decode of the group.
        seek_us: Option<i64>,
    },
    /// Convert the frame at `pts_us` for one stream.
    Convert {
        /// Consumer.
        stream: StreamId,
        /// Ticket to acknowledge.
        ticket: WorkId,
        /// Stream generation the work belongs to.
        generation: Generation,
        /// Frame to convert.
        pts_us: i64,
    },
    /// The converted frame is current; present it.
    Present {
        /// Consumer.
        stream: StreamId,
        /// Stream generation.
        generation: Generation,
        /// Presented frame timestamp.
        pts_us: i64,
    },
    /// Advance a simulation stream by `steps` fixed steps (never above the configured bound).
    Simulate {
        /// Consumer.
        stream: StreamId,
        /// Steps to run.
        steps: u32,
    },
    /// Stop in-flight work; the caller must still acknowledge the ticket when it ends.
    Cancel {
        /// Ticket being cancelled.
        ticket: WorkId,
    },
    /// Clear temporal conversion/stabilization history for a stream before its next publication
    /// (seek, source/settings/topology change, or loop restart).
    ResetHistory {
        /// Consumer.
        stream: StreamId,
        /// Stream generation that owns the fresh history.
        generation: Generation,
    },
    /// A non-looping or finite-loop stream played its final frame; nothing more will be decoded.
    PlaybackEnded {
        /// Consumer.
        stream: StreamId,
    },
    /// The stream failed and holds nothing; it stays idle until its inputs change.
    StreamFailed {
        /// Failed consumer.
        stream: StreamId,
    },
    /// The requested temporary transition memory could not be reserved.
    TransitionDenied {
        /// Consumer.
        stream: StreamId,
    },
}

/// The ordered result of one tick.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RuntimeActions {
    /// Actions in deterministic order.
    pub actions: Vec<RuntimeAction>,
}

impl RuntimeActions {
    /// Returns whether the tick requested no work at all.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.actions.is_empty()
    }
}

/// Scheduler bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SchedulerConfig {
    /// Decoded frames per group; 2 through [`MAX_QUEUE_DEPTH`].
    pub queue_depth: usize,
    /// Maximum elapsed nanoseconds one tick may account for.
    pub max_catch_up_ns: NonZeroU64,
    /// Maximum simulation steps per stream per tick.
    pub max_simulation_steps: u32,
}

impl SchedulerConfig {
    /// Two queued frames, a 250 ms catch-up clamp, and four simulation steps.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            queue_depth: 2,
            max_catch_up_ns: NonZeroU64::new(250_000_000).expect("nonzero"),
            max_simulation_steps: 4,
        }
    }
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Deterministic counters for tests and diagnostics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SchedulerSnapshot {
    /// Registered streams (including failed ones).
    pub streams: usize,
    /// Live decoder groups.
    pub decoder_groups: usize,
    /// Completed frames queued across all groups.
    pub queued_frames: usize,
    /// Largest single-group queue depth including in-flight decodes.
    pub max_group_depth: usize,
    /// In-flight decodes.
    pub decodes_in_flight: usize,
    /// In-flight conversions.
    pub converts_in_flight: usize,
    /// Cancelled jobs whose permits await worker acknowledgement.
    pub cancelled_awaiting_ack: usize,
    /// Completions dropped because their work was cancelled, obsolete, or unknown.
    pub stale_dropped: u64,
    /// Prepared loop-crossfade segments currently charged to the budget.
    pub crossfade_segments: usize,
}

/// How many times a looping stream plays before it ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoopPolicy {
    /// Play once and end.
    Once,
    /// Play exactly this many times in total (matches `AnimationLoops::Finite`).
    Finite(NonZeroU32),
    /// Repeat forever.
    Infinite,
}

impl LoopPolicy {
    fn repeats_after(self, plays_done: u32) -> bool {
        match self {
            Self::Once => false,
            Self::Finite(plays) => plays_done < plays.get(),
            Self::Infinite => true,
        }
    }
}

/// Why a loop crossfade could not be prepared.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrossfadeError {
    /// The stream is not registered.
    UnknownStream,
    /// The stream's loop policy is [`LoopPolicy::Once`]; there is no loop to blend.
    NotLooping,
    /// Segments are already prepared for this stream.
    AlreadyPrepared,
    /// The two segments do not fit the aggregate memory budget; nothing remains reserved.
    OverBudget,
}

/// Returns the end of a frame, or `None` unless the duration is positive and the sum fits.
///
/// Loop ends must come from positive normalized durations: a zero-length loop would restart
/// without ever presenting time.
#[must_use]
pub fn frame_end_us(pts_us: i64, duration_us: i64) -> Option<i64> {
    if duration_us <= 0 {
        return None;
    }
    pts_us.checked_add(duration_us)
}

/// Where a seek must start decoding, and the position it must decode up to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SeekPlan {
    /// Random-access (keyframe) position the decoder restarts from after a flush.
    pub decode_from_us: i64,
    /// Requested presentation position; frames before it are preroll, never delivered.
    pub target_us: i64,
}

/// Selects the latest keyframe at or before `target_us`; when the target precedes every
/// keyframe the earliest keyframe is used. Returns `None` for an empty keyframe list.
#[must_use]
pub fn plan_seek(keyframes_us: &[i64], target_us: i64) -> Option<SeekPlan> {
    let decode_from_us = keyframes_us
        .iter()
        .copied()
        .filter(|keyframe| *keyframe <= target_us)
        .max()
        .or_else(|| keyframes_us.iter().copied().min())?;
    Some(SeekPlan {
        decode_from_us,
        target_us,
    })
}

/// Permits retained for cancelled work until the worker acknowledges it.
#[derive(Debug)]
struct Held {
    _concurrency: ConcurrencyPermit,
    _memory: Vec<MemoryPermit>,
}

#[derive(Debug)]
struct DecodeFlight {
    ticket: WorkId,
    generation: Generation,
    decode: ConcurrencyPermit,
    frame: MemoryPermit,
}

#[derive(Debug)]
struct ConvertFlight {
    ticket: WorkId,
    generation: Generation,
    pts_us: i64,
    cpu: ConcurrencyPermit,
    scratch: MemoryPermit,
    frame: MemoryPermit,
}

#[derive(Debug)]
struct Queued {
    pts_us: i64,
    _memory: MemoryPermit,
}

#[derive(Clone, Copy, Debug)]
enum Decoded {
    Frame(i64),
    Eof(i64),
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct GroupKey {
    source: u64,
    timeline: u64,
    seek_epoch: u64,
    rate: (u32, u32),
    class: u8,
}

#[derive(Debug)]
struct Group {
    id: DecoderId,
    generation: Generation,
    start_us: i64,
    clock: Option<MediaClock>,
    frame_cost: MemoryUsage,
    members: BTreeSet<StreamId>,
    queue: Vec<Queued>,
    decode: Option<DecodeFlight>,
    first_decode_sent: bool,
    satisfied: bool,
    /// End of the final frame once the decoder reported end of stream.
    eof: Option<i64>,
    plays_done: u32,
    ended: bool,
}

#[derive(Debug)]
struct Stream {
    spec: StreamSpec,
    generation: Generation,
    key: Option<GroupKey>,
    failed: bool,
    convert: Option<ConvertFlight>,
    presented: Option<(i64, MemoryPermit)>,
    transition: Option<MemoryPermit>,
    sim_acc_ns: u64,
    loop_policy: LoopPolicy,
    crossfade: Option<[MemoryPermit; 2]>,
}

/// Composes the shared resource budget, media clocks, and generations into per-tick actions.
#[derive(Debug)]
pub struct Scheduler {
    budget: ResourceBudget,
    config: SchedulerConfig,
    resume: ResumeClock,
    last_tick: MonoTime,
    topology_epoch: u64,
    next_generation: Generation,
    next_work: u64,
    next_decoder: u64,
    streams: BTreeMap<StreamId, Stream>,
    groups: BTreeMap<GroupKey, Group>,
    cancelled: BTreeMap<WorkId, Held>,
    stale_dropped: u64,
}

impl Scheduler {
    /// Creates a scheduler over a shared budget; `start` is the first tick's baseline.
    pub fn new(
        budget: ResourceBudget,
        config: SchedulerConfig,
        start: MonoTime,
    ) -> Result<Self, RuntimeError> {
        if !(2..=MAX_QUEUE_DEPTH).contains(&config.queue_depth) || config.max_simulation_steps == 0
        {
            return Err(RuntimeError::InvalidCapacity);
        }
        Ok(Self {
            budget,
            config,
            resume: ResumeClock::new(start.as_nanos(), 0, config.max_catch_up_ns),
            last_tick: start,
            topology_epoch: 0,
            next_generation: Generation::INITIAL,
            next_work: 1,
            next_decoder: 1,
            streams: BTreeMap::new(),
            groups: BTreeMap::new(),
            cancelled: BTreeMap::new(),
            stale_dropped: 0,
        })
    }

    /// Returns deterministic counters.
    #[must_use]
    pub fn snapshot(&self) -> SchedulerSnapshot {
        SchedulerSnapshot {
            streams: self.streams.len(),
            decoder_groups: self.groups.len(),
            queued_frames: self.groups.values().map(|group| group.queue.len()).sum(),
            max_group_depth: self
                .groups
                .values()
                .map(|group| group.queue.len() + usize::from(group.decode.is_some()))
                .max()
                .unwrap_or(0),
            decodes_in_flight: self.groups.values().filter(|g| g.decode.is_some()).count(),
            converts_in_flight: self
                .streams
                .values()
                .filter(|stream| stream.convert.is_some())
                .count(),
            cancelled_awaiting_ack: self.cancelled.len(),
            stale_dropped: self.stale_dropped,
            crossfade_segments: self
                .streams
                .values()
                .filter(|stream| stream.crossfade.is_some())
                .count()
                * 2,
        }
    }

    /// Sets how many times a stream loops; takes effect when its decoder reports end of stream.
    /// Returns whether the stream is registered.
    pub fn set_loop_policy(&mut self, stream: StreamId, policy: LoopPolicy) -> bool {
        self.streams
            .get_mut(&stream)
            .map(|s| s.loop_policy = policy)
            .is_some()
    }

    /// Returns how many full plays the stream's decoder group has completed.
    #[must_use]
    pub fn plays_completed(&self, stream: StreamId) -> Option<u32> {
        let key = self.streams.get(&stream)?.key?;
        self.groups.get(&key).map(|group| group.plays_done)
    }

    /// Prepares the two segments of an explicit seamless-loop crossfade.
    ///
    /// Both segments are charged to the shared memory budget or neither is: an over-budget
    /// request is denied and leaves nothing reserved. This only reserves memory for the caller's
    /// blend; it does not make a discontinuous source seamless.
    pub fn request_loop_crossfade(
        &mut self,
        stream: StreamId,
        segment_cost: MemoryUsage,
    ) -> Result<(), CrossfadeError> {
        let state = self
            .streams
            .get_mut(&stream)
            .ok_or(CrossfadeError::UnknownStream)?;
        if state.loop_policy == LoopPolicy::Once {
            return Err(CrossfadeError::NotLooping);
        }
        if state.crossfade.is_some() {
            return Err(CrossfadeError::AlreadyPrepared);
        }
        let first = self
            .budget
            .try_reserve_memory(segment_cost)
            .map_err(|_| CrossfadeError::OverBudget)?;
        // A failed second reservation drops `first`, releasing it.
        let second = self
            .budget
            .try_reserve_memory(segment_cost)
            .map_err(|_| CrossfadeError::OverBudget)?;
        state.crossfade = Some([first, second]);
        Ok(())
    }

    /// Releases a stream's prepared crossfade segments.
    pub fn release_loop_crossfade(&mut self, stream: StreamId) {
        if let Some(state) = self.streams.get_mut(&stream) {
            state.crossfade = None;
        }
    }

    /// Returns the generation currently owned by a stream.
    #[must_use]
    pub fn stream_generation(&self, stream: StreamId) -> Option<Generation> {
        self.streams.get(&stream).map(|state| state.generation)
    }

    /// Returns the timestamp of the frame a stream currently presents.
    #[must_use]
    pub fn presented_pts(&self, stream: StreamId) -> Option<i64> {
        self.streams
            .get(&stream)
            .and_then(|state| state.presented.as_ref().map(|(pts, _)| *pts))
    }

    /// Drops every stream, queue, and in-flight job (shutdown); all permits are released,
    /// including those of cancelled jobs, because the caller is abandoning the workers.
    pub fn release_all(&mut self) {
        self.groups.clear();
        self.streams.clear();
        self.cancelled.clear();
    }

    /// Advances the scheduler to `now` and returns the work the caller must perform.
    pub fn tick(&mut self, now: MonoTime, inputs: &RuntimeInputs) -> RuntimeActions {
        let mut out = RuntimeActions::default();
        let now = now.max(self.last_tick);
        self.apply_topology(inputs.topology_epoch, &mut out);
        self.reconcile(now, inputs, &mut out);
        for event in &inputs.events {
            self.apply_event(*event, &mut out);
        }
        let raw_gap = now.as_nanos() - self.last_tick.as_nanos();
        let delta_ns = self.resume.tick_delta_ns(now.as_nanos());
        let suspended = raw_gap > self.config.max_catch_up_ns.get();
        self.advance(now, delta_ns, suspended, &mut out);
        self.last_tick = now;
        out
    }

    fn fresh_generation(&mut self) -> Option<Generation> {
        let current = self.next_generation;
        self.next_generation = current.checked_next()?;
        Some(current)
    }

    fn fresh_ticket(&mut self) -> WorkId {
        let ticket = WorkId(self.next_work);
        self.next_work += 1;
        ticket
    }

    fn apply_topology(&mut self, epoch: u64, out: &mut RuntimeActions) {
        if epoch == self.topology_epoch {
            return;
        }
        self.topology_epoch = epoch;
        let keys: Vec<GroupKey> = self.groups.keys().copied().collect();
        for key in keys {
            self.teardown_group(key, out);
        }
        let ids: Vec<StreamId> = self.streams.keys().copied().collect();
        for id in ids {
            self.reset_stream(id, out);
        }
    }

    fn cancel_convert(&mut self, id: StreamId, out: &mut RuntimeActions) {
        let Some(flight) = self.streams.get_mut(&id).and_then(|s| s.convert.take()) else {
            return;
        };
        let ConvertFlight {
            ticket,
            cpu,
            scratch,
            frame,
            ..
        } = flight;
        self.cancelled.insert(
            ticket,
            Held {
                _concurrency: cpu,
                _memory: vec![scratch, frame],
            },
        );
        out.actions.push(RuntimeAction::Cancel { ticket });
    }

    /// Advances the stream's generation and drops everything it owned.
    fn reset_stream(&mut self, id: StreamId, out: &mut RuntimeActions) {
        self.cancel_convert(id, out);
        let generation = self.fresh_generation();
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        stream.presented = None;
        stream.key = None;
        stream.sim_acc_ns = 0;
        stream.crossfade = None;
        match generation {
            Some(generation) => {
                stream.generation = generation;
                stream.failed = false;
                out.actions.push(RuntimeAction::ResetHistory {
                    stream: id,
                    generation,
                });
            }
            None => stream.failed = true,
        }
    }

    fn teardown_group(&mut self, key: GroupKey, out: &mut RuntimeActions) {
        let Some(mut group) = self.groups.remove(&key) else {
            return;
        };
        if let Some(DecodeFlight {
            ticket,
            decode,
            frame,
            ..
        }) = group.decode.take()
        {
            self.cancelled.insert(
                ticket,
                Held {
                    _concurrency: decode,
                    _memory: vec![frame],
                },
            );
            out.actions.push(RuntimeAction::Cancel { ticket });
        }
        for member in &group.members {
            if let Some(stream) = self.streams.get_mut(member) {
                stream.key = None;
            }
        }
    }

    fn leave_group(&mut self, id: StreamId, out: &mut RuntimeActions) {
        let Some(key) = self.streams.get_mut(&id).and_then(|s| s.key.take()) else {
            return;
        };
        let empty = self.groups.get_mut(&key).is_some_and(|group| {
            group.members.remove(&id);
            group.members.is_empty()
        });
        if empty {
            self.teardown_group(key, out);
        }
    }

    fn fail_stream(&mut self, id: StreamId, out: &mut RuntimeActions) {
        self.leave_group(id, out);
        self.cancel_convert(id, out);
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.presented = None;
            stream.transition = None;
            stream.crossfade = None;
            stream.failed = true;
            out.actions.push(RuntimeAction::StreamFailed { stream: id });
        }
    }

    fn reconcile(&mut self, now: MonoTime, inputs: &RuntimeInputs, out: &mut RuntimeActions) {
        let mut seen = BTreeSet::new();
        let mut specs: Vec<StreamSpec> = inputs
            .streams
            .iter()
            .copied()
            .filter(|spec| seen.insert(spec.stream))
            .collect();
        let gone: Vec<StreamId> = self
            .streams
            .keys()
            .copied()
            .filter(|id| !seen.contains(id))
            .collect();
        for id in gone {
            self.leave_group(id, out);
            self.cancel_convert(id, out);
            self.streams.remove(&id);
        }
        specs.sort_by_key(|spec| spec.stream);
        for spec in specs {
            self.reconcile_one(now, spec, out);
        }
    }

    fn reconcile_one(&mut self, now: MonoTime, spec: StreamSpec, out: &mut RuntimeActions) {
        let id = spec.stream;
        match self.streams.get(&id) {
            None => {
                let Some(generation) = self.fresh_generation() else {
                    return;
                };
                self.streams.insert(
                    id,
                    Stream {
                        spec,
                        generation,
                        key: None,
                        failed: false,
                        convert: None,
                        presented: None,
                        transition: None,
                        sim_acc_ns: 0,
                        loop_policy: LoopPolicy::Once,
                        crossfade: None,
                    },
                );
            }
            Some(existing) => {
                if existing.spec.source != spec.source
                    || existing.spec.seek_epoch != spec.seek_epoch
                    || existing.spec.settings_epoch != spec.settings_epoch
                {
                    self.leave_group(id, out);
                    self.reset_stream(id, out);
                }
            }
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        stream.spec = spec;
        if stream.failed {
            return;
        }
        // Temporary transition memory: reserved once, released when no longer requested.
        match (spec.transition_cost, stream.transition.is_some()) {
            (Some(cost), false) => match self.budget.try_reserve_memory(cost) {
                Ok(permit) => stream.transition = Some(permit),
                Err(_) => out
                    .actions
                    .push(RuntimeAction::TransitionDenied { stream: id }),
            },
            (None, true) => stream.transition = None,
            _ => {}
        }
        let wanted = match spec.content {
            StreamContent::Simulation { .. } => None,
            _ => Some(GroupKey {
                source: spec.source,
                timeline: spec.timeline,
                seek_epoch: spec.seek_epoch,
                rate: (spec.rate.numerator(), spec.rate.denominator()),
                class: spec.content.class(),
            }),
        };
        if stream.key == wanted {
            return;
        }
        self.leave_group(id, out);
        let Some(key) = wanted else { return };
        if !self.groups.contains_key(&key) && self.create_group(key, &spec, now).is_none() {
            self.fail_stream(id, out);
            return;
        }
        if let Some(group) = self.groups.get_mut(&key) {
            group.members.insert(id);
        }
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.key = Some(key);
        }
    }

    fn create_group(&mut self, key: GroupKey, spec: &StreamSpec, now: MonoTime) -> Option<()> {
        let generation = self.fresh_generation()?;
        let clock = match spec.content {
            StreamContent::Playing | StreamContent::Paused => {
                let mut clock = MediaClock::new(spec.start_us, now, spec.rate).ok()?;
                if spec.content == StreamContent::Paused {
                    clock.pause(now).ok()?;
                }
                Some(clock)
            }
            _ => None,
        };
        let id = DecoderId(self.next_decoder);
        self.next_decoder += 1;
        self.groups.insert(
            key,
            Group {
                id,
                generation,
                start_us: spec.start_us,
                clock,
                frame_cost: spec.frame_cost,
                members: BTreeSet::new(),
                queue: Vec::new(),
                decode: None,
                first_decode_sent: false,
                satisfied: false,
                eof: None,
                plays_done: 0,
                ended: false,
            },
        );
        Some(())
    }

    fn apply_event(&mut self, event: RuntimeEvent, out: &mut RuntimeActions) {
        match event {
            RuntimeEvent::DecodeComplete { ticket, pts_us } => {
                self.finish_decode(ticket, Decoded::Frame(pts_us), out);
            }
            RuntimeEvent::DecodeEof { ticket, end_us } => {
                self.finish_decode(ticket, Decoded::Eof(end_us), out);
            }
            RuntimeEvent::DecodeFailed { ticket } => {
                self.finish_decode(ticket, Decoded::Failed, out);
            }
            RuntimeEvent::ConvertComplete { ticket } => self.finish_convert(ticket, true, out),
            RuntimeEvent::ConvertFailed { ticket } => self.finish_convert(ticket, false, out),
        }
    }

    fn finish_decode(&mut self, ticket: WorkId, result: Decoded, out: &mut RuntimeActions) {
        let owner = self
            .groups
            .iter()
            .find(|(_, group)| group.decode.as_ref().is_some_and(|f| f.ticket == ticket))
            .map(|(key, _)| *key);
        let Some(key) = owner else {
            if self.cancelled.remove(&ticket).is_none() {
                self.stale_dropped += 1;
            }
            return;
        };
        let Some(group) = self.groups.get_mut(&key) else {
            return;
        };
        let Some(flight) = group.decode.take() else {
            return;
        };
        if !flight.generation.is_current(group.generation) {
            self.stale_dropped += 1;
            return;
        }
        let DecodeFlight { frame, decode, .. } = flight;
        drop(decode);
        match result {
            Decoded::Frame(pts_us) => {
                let at = group
                    .queue
                    .partition_point(|queued| queued.pts_us <= pts_us);
                group.queue.insert(
                    at,
                    Queued {
                        pts_us,
                        _memory: frame,
                    },
                );
                group.satisfied = true;
            }
            Decoded::Eof(end_us) => {
                drop(frame);
                let last = group.queue.last().map_or(group.start_us, |q| q.pts_us);
                if end_us <= last {
                    // A nonpositive final duration would loop without presenting any time.
                    let members: Vec<StreamId> = group.members.iter().copied().collect();
                    for member in members {
                        self.fail_stream(member, out);
                    }
                } else {
                    group.eof = Some(end_us);
                    group.satisfied = true;
                }
            }
            Decoded::Failed => {
                drop(frame);
                let members: Vec<StreamId> = group.members.iter().copied().collect();
                for member in members {
                    self.fail_stream(member, out);
                }
            }
        }
    }

    fn finish_convert(&mut self, ticket: WorkId, ok: bool, out: &mut RuntimeActions) {
        let owner = self
            .streams
            .iter()
            .find(|(_, s)| s.convert.as_ref().is_some_and(|f| f.ticket == ticket))
            .map(|(id, _)| *id);
        let Some(id) = owner else {
            if self.cancelled.remove(&ticket).is_none() {
                self.stale_dropped += 1;
            }
            return;
        };
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        let Some(flight) = stream.convert.take() else {
            return;
        };
        let ConvertFlight {
            generation,
            pts_us,
            cpu,
            scratch,
            frame,
            ..
        } = flight;
        drop(cpu);
        drop(scratch);
        if !ok {
            drop(frame);
            self.fail_stream(id, out);
            return;
        }
        let obsolete = stream
            .presented
            .as_ref()
            .is_some_and(|(shown, _)| *shown >= pts_us);
        if !generation.is_current(stream.generation) || obsolete {
            self.stale_dropped += 1;
            return;
        }
        stream.presented = Some((pts_us, frame));
        out.actions.push(RuntimeAction::Present {
            stream: id,
            generation,
            pts_us,
        });
    }

    fn advance(&mut self, now: MonoTime, delta_ns: u64, suspended: bool, out: &mut RuntimeActions) {
        let keys: Vec<GroupKey> = self.groups.keys().copied().collect();
        for key in keys {
            self.advance_group(key, now, suspended, out);
        }
        let max_steps = self.config.max_simulation_steps;
        for (id, stream) in &mut self.streams {
            let StreamContent::Simulation { step_ns } = stream.spec.content else {
                continue;
            };
            if stream.failed {
                continue;
            }
            stream.sim_acc_ns = stream.sim_acc_ns.saturating_add(delta_ns);
            let whole = stream.sim_acc_ns / step_ns;
            let steps = u32::try_from(whole).unwrap_or(u32::MAX).min(max_steps);
            // Work beyond the bound is discarded, never replayed on later ticks.
            stream.sim_acc_ns = if whole > u64::from(steps) {
                stream.sim_acc_ns % step_ns
            } else {
                stream.sim_acc_ns - u64::from(steps) * step_ns.get()
            };
            if steps > 0 {
                out.actions
                    .push(RuntimeAction::Simulate { stream: *id, steps });
            }
        }
    }

    fn advance_group(
        &mut self,
        key: GroupKey,
        now: MonoTime,
        suspended: bool,
        out: &mut RuntimeActions,
    ) {
        let depth = self.config.queue_depth;
        let last_tick = self.last_tick;
        let Some(group) = self.groups.get_mut(&key) else {
            return;
        };
        let media_time = match group.clock.as_mut() {
            None => Some(i64::MAX),
            Some(clock) => {
                let mut result = Ok(());
                if suspended && !clock.is_paused() {
                    // Freeze across the suspend gap instead of replaying it.
                    result = clock
                        .media_time_at(last_tick)
                        .and_then(|position| clock.seek(position, now));
                }
                result.and_then(|()| clock.media_time_at(now)).ok()
            }
        };
        let Some(mut media_time) = media_time else {
            let members: Vec<StreamId> = group.members.iter().copied().collect();
            for member in members {
                self.fail_stream(member, out);
            }
            return;
        };

        // Newest due frame wins; older queued frames are obsolete presentation work.
        if let Some(newest) = group.queue.iter().rposition(|q| q.pts_us <= media_time) {
            group.queue.drain(..newest);
        }

        if let Some(end_us) = group.eof
            && !group.ended
            && media_time >= end_us
            && group.clock.is_some_and(|clock| !clock.is_paused())
        {
            let last = group.queue.last().map(|q| q.pts_us);
            // Delayed tail frames must be converted and presented before the loop turns over.
            let drained = group.members.iter().all(|member| {
                self.streams.get(member).is_some_and(|stream| {
                    stream.convert.is_none()
                        && match (last, stream.presented.as_ref()) {
                            (None, _) => true,
                            (Some(last), Some((shown, _))) => *shown >= last,
                            (Some(_), None) => false,
                        }
                })
            });
            if drained {
                group.plays_done = group.plays_done.saturating_add(1);
                let policy = group
                    .members
                    .iter()
                    .next()
                    .and_then(|member| self.streams.get(member))
                    .map_or(LoopPolicy::Once, |stream| stream.loop_policy);
                let restart = if policy.repeats_after(group.plays_done) {
                    group
                        .clock
                        .as_mut()
                        .map(|clock| clock.seek(group.start_us, now))
                } else {
                    None
                };
                match restart {
                    Some(Ok(())) => {
                        // Return to the selected start with a fresh decode point and no history.
                        group.queue.clear();
                        group.eof = None;
                        group.first_decode_sent = false;
                        group.satisfied = false;
                        media_time = group.start_us;
                        for member in &group.members {
                            if let Some(stream) = self.streams.get_mut(member) {
                                stream.presented = None;
                                out.actions.push(RuntimeAction::ResetHistory {
                                    stream: *member,
                                    generation: stream.generation,
                                });
                            }
                        }
                    }
                    Some(Err(_)) => {
                        let members: Vec<StreamId> = group.members.iter().copied().collect();
                        for member in members {
                            self.fail_stream(member, out);
                        }
                        return;
                    }
                    None => {
                        group.ended = true;
                        for member in &group.members {
                            out.actions
                                .push(RuntimeAction::PlaybackEnded { stream: *member });
                        }
                    }
                }
            }
        }

        let in_flight = usize::from(group.decode.is_some());
        let wants_decode = if group.eof.is_some() {
            false
        } else if key.class == PLAYING_CLASS {
            group.queue.len() + in_flight < depth
        } else {
            !group.satisfied && group.queue.is_empty() && in_flight == 0
        };
        if wants_decode
            && group.decode.is_none()
            && let (Ok(decode), Ok(frame)) = (
                self.budget.try_acquire_decode(),
                self.budget.try_reserve_memory(group.frame_cost),
            )
        {
            {
                let ticket = WorkId(self.next_work);
                self.next_work += 1;
                let seek_us = (!group.first_decode_sent).then_some(group.start_us);
                group.first_decode_sent = true;
                group.decode = Some(DecodeFlight {
                    ticket,
                    generation: group.generation,
                    decode,
                    frame,
                });
                out.actions.push(RuntimeAction::Decode {
                    decoder: group.id,
                    ticket,
                    generation: group.generation,
                    seek_us,
                });
            }
        }

        let Some(pts_us) = group
            .queue
            .iter()
            .rposition(|q| q.pts_us <= media_time)
            .map(|index| group.queue[index].pts_us)
        else {
            return;
        };
        let frame_cost = group.frame_cost;
        let members: Vec<StreamId> = group.members.iter().copied().collect();
        for member in members {
            let ticket = self.fresh_ticket();
            let Some(stream) = self.streams.get_mut(&member) else {
                continue;
            };
            if stream.convert.is_some()
                || stream
                    .presented
                    .as_ref()
                    .is_some_and(|(shown, _)| *shown >= pts_us)
            {
                continue;
            }
            let (Ok(cpu), Ok(scratch), Ok(frame)) = (
                self.budget.try_acquire_cpu(),
                self.budget.try_reserve_memory(stream.spec.scratch_cost),
                self.budget.try_reserve_memory(frame_cost),
            ) else {
                continue;
            };
            stream.convert = Some(ConvertFlight {
                ticket,
                generation: stream.generation,
                pts_us,
                cpu,
                scratch,
                frame,
            });
            out.actions.push(RuntimeAction::Convert {
                stream: member,
                ticket,
                generation: stream.generation,
                pts_us,
            });
        }
    }
}
