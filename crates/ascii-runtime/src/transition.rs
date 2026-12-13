//! Bounded transition lifecycle for transactional Apply (FX-013).
//!
//! This module owns *policy and resource accounting only*: which scenes are retained, when an
//! overlap is admitted, when a candidate may be committed, and when outgoing resources are
//! released. Pixel kernels live in `ascii-render::transitions`; the host passes
//! [`Running::elapsed_ms`] to them. Time is the caller's monotonic [`MonoTime`]; nothing here
//! reads a wall clock or blocks.
//!
//! Guarantees:
//! * At most [`MAX_ACTIVE_STATES`] scenes are retained for presentation (outgoing + incoming).
//! * Newest wins: a new Apply cancels a candidate still preparing; a mid-transition candidate
//!   follows [`MidTransitionPolicy`] (composite snapshot, finish, or cut).
//! * A candidate is committed only after [`TransitionController::candidate_presented`]; a failed,
//!   denied, or superseded candidate never changes the committed assignment.
//! * Exit animates only on a healthy normal stop; shutdown, lock, crash, or a broken surface
//!   release immediately and never delay the host. An exit reveals the existing OS desktop unless
//!   the caller supplies a static fallback scene; this module never requests a black wallpaper.

use crate::clock::MonoTime;

/// Maximum scenes retained for presentation at once.
pub const MAX_ACTIVE_STATES: usize = 2;
/// Reduced-motion duration cap in milliseconds.
pub const REDUCED_MOTION_MAX_MS: u32 = 150;
/// Registry maximum duration in milliseconds.
pub const MAX_DURATION_MS: u32 = 5000;

/// Retained lifecycle events (oldest dropped first).
pub const MAX_EVENTS: usize = 1024;
const NANOS_PER_MS: u64 = 1_000_000;

/// Opaque scene identity.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SceneId(pub u64);

/// Resource generations a scene's final frames depend on; retained until the scene is released.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Generations {
    /// Glyph atlas generation.
    pub atlas: u64,
    /// Device generation.
    pub device: u64,
    /// Surface generation.
    pub surface: u64,
}

/// Resources one presentable scene retains.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Scene {
    /// Identity.
    pub id: SceneId,
    /// Generations retained.
    pub generations: Generations,
    /// Texture/frame bytes retained.
    pub bytes: u64,
    /// Live decoders retained (zero for a static frame or snapshot).
    pub decoders: u32,
}

/// What to do when a candidate arrives while a transition is running.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MidTransitionPolicy {
    /// Freeze the current composite into one snapshot scene and transition from it.
    Snapshot,
    /// Complete the running transition, then transition from its result.
    Finish,
    /// Abandon the running transition and show the candidate without animation.
    Cut,
}

/// Pause/resume behavior for a running transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PausePolicy {
    /// Freeze elapsed time; resume continues.
    Freeze,
    /// Complete immediately on pause.
    Complete,
}

/// Host health when a stop or change is requested.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostHealth {
    /// Normal operation.
    Healthy,
    /// Shutdown or logout in progress.
    ShuttingDown,
    /// Session locked or suspended.
    Locked,
    /// Surface or device is broken.
    SurfaceBroken,
}

/// Transition policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransitionConfig {
    /// Duration in milliseconds, `0..=5000`; zero is immediate.
    pub duration_ms: u32,
    /// Mid-transition replacement policy.
    pub mid_transition: MidTransitionPolicy,
    /// Pause policy.
    pub pause: PausePolicy,
    /// Aggregate bytes admitted for a transition overlap (outgoing + incoming + blend output).
    pub overlap_budget_bytes: u64,
    /// Bytes of the blended output texture charged while overlapping.
    pub output_bytes: u64,
    /// Bytes of a composite snapshot.
    pub snapshot_bytes: u64,
    /// Platform reduced-motion preference.
    pub reduced_motion: bool,
}

impl TransitionConfig {
    /// Registry defaults: 350 ms, snapshot on interruption, freeze on pause.
    #[must_use]
    pub const fn new(overlap_budget_bytes: u64, output_bytes: u64) -> Self {
        Self {
            duration_ms: 350,
            mid_transition: MidTransitionPolicy::Snapshot,
            pause: PausePolicy::Freeze,
            overlap_budget_bytes,
            output_bytes,
            snapshot_bytes: output_bytes,
            reduced_motion: false,
        }
    }
}

/// Typed failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransitionError {
    /// Duration above 5000 ms.
    DurationOutOfRange,
    /// The ticket is not the newest preparing request.
    Stale,
    /// Overlap would exceed the admitted budget; the old wallpaper is intact.
    OverlapDenied {
        /// Bytes the overlap would have retained.
        needed: u64,
        /// Admitted budget.
        budget: u64,
    },
    /// Commit requested before a valid candidate frame was presented.
    NotPresented,
    /// Nothing to act on.
    NothingRunning,
}

/// Newest-wins Apply request handle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket(u64);

/// A running transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Running {
    /// Elapsed milliseconds on the monotonic transition clock.
    pub elapsed_ms: u64,
    /// Duration in milliseconds.
    pub duration_ms: u32,
    /// Reduced motion is active: the host must render a plain opacity change.
    pub reduced: bool,
}

/// Result of [`TransitionController::tick`].
#[derive(Debug, Eq, PartialEq)]
pub enum Tick {
    /// No transition.
    Idle,
    /// Still running.
    Running(Running),
    /// Completed on this tick; the outgoing scene's resources are listed for release.
    Finished(Vec<Scene>),
}

/// How an admitted candidate is shown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    /// Candidate appears over nothing (first show).
    Entrance,
    /// Outgoing to candidate.
    Change,
    /// Shown without animation.
    Cut,
}

/// Admission result for a candidate.
#[derive(Debug, Eq, PartialEq)]
pub struct Admission {
    /// Presentation mode.
    pub mode: Mode,
    /// Duration (reduced-motion applied; zero for a cut).
    pub duration_ms: u32,
    /// Scenes whose decoders/textures the host must release now.
    pub released: Vec<Scene>,
}

/// A candidate refused by the controller; the host still owns and must release `scene`.
#[derive(Debug, Eq, PartialEq)]
pub struct Rejected {
    /// Reason.
    pub error: TransitionError,
    /// The unadmitted candidate.
    pub scene: Scene,
}

/// Result of an exit request.
#[derive(Debug, Eq, PartialEq)]
pub struct ExitOutcome {
    /// An exit animation started.
    pub animated: bool,
    /// The OS desktop is revealed (no static fallback); never forced black.
    pub reveals_os_desktop: bool,
    /// Scenes to release immediately.
    pub released: Vec<Scene>,
}

/// Retained resource totals.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Counters {
    /// Retained scenes.
    pub scenes: u32,
    /// Retained decoders.
    pub decoders: u32,
    /// Retained bytes (scenes plus the overlap output while overlapping).
    pub bytes: u64,
}

/// Ordered lifecycle events for audit and tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    /// Apply started preparing a candidate.
    Prepare(u64),
    /// A preparing candidate was superseded.
    Cancelled(u64),
    /// Overlap refused.
    OverlapDenied(u64),
    /// Candidate admitted and transition started.
    Started(u64),
    /// Valid candidate frame presented.
    Presented(u64),
    /// Assignment committed.
    Committed(u64),
    /// Candidate failed or was abandoned before commit.
    Failed(u64),
    /// Transition ended.
    Finished,
}

#[derive(Clone, Copy, Debug)]
struct Active {
    ticket: u64,
    start: u64,
    frozen_at: Option<u64>,
    paused_total: u64,
    duration_ms: u32,
    reduced: bool,
    presented: bool,
}

/// Single-owner transition controller; every transition requires exclusive access.
#[derive(Debug)]
pub struct TransitionController {
    config: TransitionConfig,
    displayed: Option<Scene>,
    outgoing: Option<Scene>,
    active: Option<Active>,
    preparing: Option<u64>,
    next_ticket: u64,
    next_snapshot: u64,
    committed: Option<SceneId>,
    pending_commit: Option<(u64, Scene, bool)>,
    safety: bool,
    paused: bool,
    last_now: u64,
    events: Vec<Event>,
    peak: Counters,
    peak_active: usize,
}

impl TransitionController {
    /// Creates a controller.
    ///
    /// # Errors
    /// Returns [`TransitionError::DurationOutOfRange`] above 5000 ms.
    pub fn new(config: TransitionConfig) -> Result<Self, TransitionError> {
        if config.duration_ms > MAX_DURATION_MS {
            return Err(TransitionError::DurationOutOfRange);
        }
        Ok(Self {
            config,
            displayed: None,
            outgoing: None,
            active: None,
            preparing: None,
            next_ticket: 1,
            next_snapshot: u64::MAX,
            committed: None,
            pending_commit: None,
            safety: false,
            paused: false,
            last_now: 0,
            events: Vec::new(),
            peak: Counters::default(),
            peak_active: 0,
        })
    }

    /// Starts Apply; the old wallpaper stays untouched while the candidate prepares. Any earlier
    /// preparing request is cancelled (newest wins).
    pub fn begin_apply(&mut self) -> Ticket {
        let id = self.next_ticket;
        self.next_ticket += 1;
        if let Some(old) = self.preparing.replace(id) {
            self.push(Event::Cancelled(old));
        }
        self.push(Event::Prepare(id));
        Ticket(id)
    }

    /// Offers a prepared candidate with a valid first frame.
    ///
    /// # Errors
    /// [`Rejected`] with `Stale` for a superseded ticket, or `OverlapDenied` when the aggregate
    /// overlap would exceed the budget. In both cases nothing retained changes; the host may retry
    /// the same ticket or call [`Self::cut_in`].
    pub fn candidate_ready(&mut self, ticket: Ticket, scene: Scene) -> Result<Admission, Rejected> {
        if self.preparing != Some(ticket.0) {
            return Err(Rejected {
                error: TransitionError::Stale,
                scene,
            });
        }
        let duration_ms = self.effective_duration();
        if duration_ms == 0 || self.safety {
            return Ok(self.cut_admit(ticket.0, scene));
        }
        // Prospective retained set after the mid-transition policy.
        let running = self.active.is_some();
        let (keep_outgoing, extra): (Option<Scene>, u64) =
            match (running, self.config.mid_transition) {
                (true, MidTransitionPolicy::Cut) => return Ok(self.cut_admit(ticket.0, scene)),
                (true, MidTransitionPolicy::Snapshot) => (
                    Some(Scene {
                        id: SceneId(0),
                        generations: self
                            .displayed
                            .map_or(Generations::default(), |s| s.generations),
                        bytes: self.config.snapshot_bytes,
                        decoders: 0,
                    }),
                    0,
                ),
                _ => (self.displayed, 0),
            };
        let needed =
            keep_outgoing.map_or(0, |s| s.bytes) + scene.bytes + self.config.output_bytes + extra;
        if needed > self.config.overlap_budget_bytes {
            self.push(Event::OverlapDenied(ticket.0));
            return Err(Rejected {
                error: TransitionError::OverlapDenied {
                    needed,
                    budget: self.config.overlap_budget_bytes,
                },
                scene,
            });
        }
        let mut released = Vec::new();
        let mode;
        match (running, self.config.mid_transition) {
            (true, MidTransitionPolicy::Snapshot) => {
                let id = self.next_snapshot;
                self.next_snapshot -= 1;
                let mut snap = keep_outgoing.expect("snapshot scene");
                snap.id = SceneId(id);
                released.extend(self.outgoing.take());
                released.extend(self.displayed.take());
                self.outgoing = Some(snap);
                mode = Mode::Change;
            }
            (true, _) => {
                // Finish: the in-flight outgoing ends now; the in-flight incoming becomes outgoing.
                released.extend(self.outgoing.take());
                mode = Mode::Change;
                self.outgoing = self.displayed.take();
            }
            (false, _) => {
                self.outgoing = self.displayed.take();
                mode = if self.outgoing.is_some() {
                    Mode::Change
                } else {
                    Mode::Entrance
                };
            }
        }
        self.void_pending_commit();
        self.displayed = Some(scene);
        self.preparing = None;
        self.active = Some(Active {
            ticket: ticket.0,
            start: self.last_now,
            frozen_at: self.paused.then_some(self.last_now),
            paused_total: 0,
            duration_ms,
            reduced: self.config.reduced_motion,
            presented: false,
        });
        self.pending_commit = Some((ticket.0, scene, false));
        self.push(Event::Started(ticket.0));
        self.note_peaks();
        Ok(Admission {
            mode,
            duration_ms,
            released,
        })
    }

    /// Shows the candidate without animation, releasing everything it replaces. Use after an
    /// overlap denial when replacing without a transition is acceptable.
    ///
    /// # Errors
    /// [`Rejected`] with `Stale` for a superseded ticket.
    pub fn cut_in(&mut self, ticket: Ticket, scene: Scene) -> Result<Admission, Rejected> {
        if self.preparing != Some(ticket.0) {
            return Err(Rejected {
                error: TransitionError::Stale,
                scene,
            });
        }
        Ok(self.cut_admit(ticket.0, scene))
    }

    fn cut_admit(&mut self, ticket: u64, scene: Scene) -> Admission {
        let mut released = Vec::new();
        released.extend(self.outgoing.take());
        released.extend(self.displayed.take());
        self.active = None;
        self.pending_commit = Some((ticket, scene, false));
        self.displayed = Some(scene);
        self.preparing = None;
        self.push(Event::Started(ticket));
        self.note_peaks();
        Admission {
            mode: Mode::Cut,
            duration_ms: 0,
            released,
        }
    }

    fn void_pending_commit(&mut self) {
        // A superseded candidate's commit is void; the committed assignment is unchanged.
        if let Some((id, _, _)) = self.pending_commit.take() {
            self.push(Event::Failed(id));
        }
    }

    fn push(&mut self, event: Event) {
        if self.events.len() >= MAX_EVENTS {
            self.events.remove(0);
        }
        self.events.push(event);
    }

    /// Marks the candidate's first valid frame as presented. Must precede [`Self::take_commit`].
    ///
    /// # Errors
    /// `Stale` if `ticket` is not the live admitted candidate.
    pub fn candidate_presented(&mut self, ticket: Ticket) -> Result<(), TransitionError> {
        match self.pending_commit.as_mut() {
            Some((id, _, presented)) if *id == ticket.0 => *presented = true,
            _ => return Err(TransitionError::Stale),
        }
        if let Some(active) = self.active.as_mut().filter(|a| a.ticket == ticket.0) {
            active.presented = true;
        }
        self.push(Event::Presented(ticket.0));
        Ok(())
    }

    /// Returns the scene id the host may now commit as the assignment.
    ///
    /// # Errors
    /// `NotPresented` before [`Self::candidate_presented`]; `Stale` if superseded.
    pub fn take_commit(&mut self, ticket: Ticket) -> Result<SceneId, TransitionError> {
        let (id, scene, presented) = self.pending_commit.ok_or(TransitionError::Stale)?;
        if id != ticket.0 {
            return Err(TransitionError::Stale);
        }
        if !presented {
            return Err(TransitionError::NotPresented);
        }
        self.pending_commit = None;
        self.committed = Some(scene.id);
        self.push(Event::Committed(id));
        Ok(scene.id)
    }

    /// Reports that preparation or presentation of the candidate failed. The committed assignment
    /// is unchanged; an admitted but never-presented overlap is rolled back to the old scene.
    ///
    /// # Returns
    /// Scenes the host must release (the failed incoming scene when it had been admitted).
    pub fn candidate_failed(&mut self, ticket: Ticket) -> Vec<Scene> {
        let mut released = Vec::new();
        if self.preparing == Some(ticket.0) {
            self.preparing = None;
        }
        if let Some((_, _, presented)) = self.pending_commit.filter(|(id, _, _)| *id == ticket.0)
            && !presented
        {
            self.pending_commit = None;
            released.extend(self.displayed.take());
            self.displayed = self.outgoing.take();
            self.active = None;
        }
        self.push(Event::Failed(ticket.0));
        released
    }

    /// Advances the monotonic transition clock (a reversed instant is clamped).
    pub fn tick(&mut self, now: MonoTime) -> Tick {
        self.last_now = self.last_now.max(now.as_nanos());
        let Some(active) = self.active else {
            return Tick::Idle;
        };
        let reference = active.frozen_at.unwrap_or(self.last_now);
        let elapsed_ns = reference
            .saturating_sub(active.start)
            .saturating_sub(active.paused_total);
        let elapsed_ms = elapsed_ns / NANOS_PER_MS;
        if elapsed_ms >= u64::from(active.duration_ms) {
            return Tick::Finished(self.finish());
        }
        Tick::Running(Running {
            elapsed_ms,
            duration_ms: active.duration_ms,
            reduced: active.reduced,
        })
    }

    fn finish(&mut self) -> Vec<Scene> {
        self.active = None;
        self.push(Event::Finished);
        self.outgoing.take().into_iter().collect()
    }

    /// Pauses playback. `Freeze` stops the transition clock; `Complete` finishes it now.
    pub fn pause(&mut self, now: MonoTime) -> Vec<Scene> {
        self.last_now = self.last_now.max(now.as_nanos());
        self.paused = true;
        match (self.config.pause, self.active.as_mut()) {
            (PausePolicy::Complete, Some(_)) => self.finish(),
            (PausePolicy::Freeze, Some(a)) if a.frozen_at.is_none() => {
                a.frozen_at = Some(self.last_now);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Resumes playback; a frozen transition continues from where it stopped.
    pub fn resume(&mut self, now: MonoTime) {
        self.last_now = self.last_now.max(now.as_nanos());
        self.paused = false;
        let last = self.last_now;
        if let Some(a) = self.active.as_mut()
            && let Some(f) = a.frozen_at.take()
        {
            a.paused_total += last.saturating_sub(f);
        }
    }

    /// Lock or suspend: take the safety path (finish now) and skip animation until
    /// [`Self::leave_safety`]. Never blocks.
    pub fn enter_safety(&mut self, now: MonoTime) -> Vec<Scene> {
        self.last_now = self.last_now.max(now.as_nanos());
        self.safety = true;
        if self.active.is_some() {
            self.finish()
        } else {
            Vec::new()
        }
    }

    /// Leaves the safety path.
    pub fn leave_safety(&mut self) {
        self.safety = false;
    }

    /// Reduced-motion preference changed. Enabling it mid-transition restarts the remainder as a
    /// short opacity change; disabling takes effect on the next transition.
    pub fn set_reduced_motion(&mut self, on: bool, now: MonoTime) {
        self.last_now = self.last_now.max(now.as_nanos());
        self.config.reduced_motion = on;
        let last = self.last_now;
        if let Some(a) = self.active.as_mut().filter(|a| on && !a.reduced) {
            a.reduced = true;
            a.start = last;
            a.paused_total = 0;
            a.frozen_at = self.paused.then_some(last);
            a.duration_ms = a.duration_ms.min(REDUCED_MOTION_MAX_MS);
        }
    }

    fn effective_duration(&self) -> u32 {
        if self.config.reduced_motion {
            self.config.duration_ms.min(REDUCED_MOTION_MAX_MS)
        } else {
            self.config.duration_ms
        }
    }

    /// Normal stop/change exit. Animates only while healthy, not paused, and not in safety; any
    /// other state releases at once so shutdown/logout is never delayed. `fallback` is the user's
    /// static fallback scene; without one the OS desktop is revealed.
    pub fn request_exit(
        &mut self,
        health: HostHealth,
        fallback: Option<Scene>,
        now: MonoTime,
    ) -> ExitOutcome {
        self.last_now = self.last_now.max(now.as_nanos());
        let animate = health == HostHealth::Healthy
            && !self.paused
            && !self.safety
            && self.effective_duration() > 0
            && self.displayed.is_some();
        let mut released = Vec::new();
        self.preparing = None;
        if animate {
            // An interrupted transition is abandoned; the displayed scene exits.
            released.extend(self.outgoing.take());
            self.outgoing = self.displayed.take();
            self.displayed = fallback;
            self.pending_commit = None;
            self.active = Some(Active {
                ticket: 0,
                start: self.last_now,
                frozen_at: None,
                paused_total: 0,
                duration_ms: self.effective_duration(),
                reduced: self.config.reduced_motion,
                presented: true,
            });
            self.push(Event::Started(0));
        } else {
            released.extend(self.outgoing.take());
            released.extend(self.displayed.take());
            self.displayed = fallback;
            self.active = None;
            self.pending_commit = None;
        }
        self.note_peaks();
        ExitOutcome {
            animated: animate,
            reveals_os_desktop: fallback.is_none(),
            released,
        }
    }

    /// Releases everything immediately (shutdown/logout); never animates or waits.
    pub fn shutdown(&mut self) -> Vec<Scene> {
        let mut released = Vec::new();
        released.extend(self.outgoing.take());
        released.extend(self.displayed.take());
        self.active = None;
        self.preparing = None;
        self.pending_commit = None;
        released
    }

    /// Scenes retained for presentation (never above [`MAX_ACTIVE_STATES`]).
    #[must_use]
    pub fn active_states(&self) -> usize {
        usize::from(self.displayed.is_some()) + usize::from(self.outgoing.is_some())
    }

    /// Current retained resource totals.
    #[must_use]
    pub fn counters(&self) -> Counters {
        let scenes: Vec<&Scene> = self.displayed.iter().chain(self.outgoing.iter()).collect();
        Counters {
            scenes: scenes.len() as u32,
            decoders: scenes.iter().map(|s| s.decoders).sum(),
            bytes: scenes.iter().map(|s| s.bytes).sum::<u64>()
                + if self.active.is_some() && self.outgoing.is_some() {
                    self.config.output_bytes
                } else {
                    0
                },
        }
    }

    /// High-water retained totals.
    #[must_use]
    pub fn peak(&self) -> Counters {
        self.peak
    }

    /// High-water retained scene count.
    #[must_use]
    pub fn peak_active_states(&self) -> usize {
        self.peak_active
    }

    /// True while a retained scene still references this atlas generation; the host must not
    /// free it yet.
    #[must_use]
    pub fn atlas_generation_retained(&self, atlas: u64) -> bool {
        self.displayed
            .iter()
            .chain(self.outgoing.iter())
            .any(|s| s.generations.atlas == atlas)
    }

    /// True while a retained scene still references this surface generation.
    #[must_use]
    pub fn surface_generation_retained(&self, surface: u64) -> bool {
        self.displayed
            .iter()
            .chain(self.outgoing.iter())
            .any(|s| s.generations.surface == surface)
    }

    /// The committed assignment, changed only by [`Self::take_commit`].
    #[must_use]
    pub const fn committed(&self) -> Option<SceneId> {
        self.committed
    }

    /// The scene currently displayed (the incoming scene during a transition).
    #[must_use]
    pub const fn displayed(&self) -> Option<Scene> {
        self.displayed
    }

    /// Lifecycle events in order.
    #[must_use]
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// True while a candidate is preparing.
    #[must_use]
    pub const fn is_preparing(&self) -> bool {
        self.preparing.is_some()
    }

    fn note_peaks(&mut self) {
        let c = self.counters();
        self.peak.scenes = self.peak.scenes.max(c.scenes);
        self.peak.decoders = self.peak.decoders.max(c.decoders);
        self.peak.bytes = self.peak.bytes.max(c.bytes);
        self.peak_active = self.peak_active.max(self.active_states());
    }
}
