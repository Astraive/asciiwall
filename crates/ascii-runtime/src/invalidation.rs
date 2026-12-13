//! Live settings invalidation planning and stale-job rejection.
//!
//! The settings registry (`ascii-config`) owns which setting has which invalidation cost. This
//! module only executes a plan for the classes a caller reports; it is not a second registry and
//! never maps setting keys itself. The seven classes follow
//! `docs/interaction/refresh-and-live-editing.md`: uniform-only, scene-state, conversion,
//! glyph-atlas, source-decoder, surface-recreate and controller-restart.
//!
//! [`LiveInvalidator`] validates a change before it mutates anything, applies cheap classes
//! immediately, debounces costly classes behind a bounded deadline, and stamps every asynchronous
//! job with the assignment generation, settings fingerprint and the class epochs the job depends
//! on. A completion is accepted only when none of those inputs moved; a delayed conversion can
//! therefore never overwrite a newer charset, and because a conversion that does not bake color
//! carries no uniform state, it cannot overwrite a newer color either. Superseded cooperative jobs
//! are cancelled through their [`CancellationToken`]; superseded non-cancelable jobs (for example a
//! decoder that cannot stop promptly) are isolated in a bounded quarantine until they report, and
//! their output is always discarded.
//!
//! Time is supplied by the caller as a monotonic [`Duration`] so tests and native owners share the
//! same deterministic debounce behavior.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use ascii_core::{CancellationToken, Generation};

/// Invalidation cost class, ordered from cheapest to most disruptive.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum InvalidationClass {
    /// Shader/uniform parameters such as color; applied immediately without new resources.
    UniformOnly,
    /// Scene simulation state such as seed, speed or history; reset without new resources.
    SceneState,
    /// Character conversion inputs such as charset or grid; prepares a replacement frame.
    Conversion,
    /// Font or glyph metrics; prepares a replacement atlas and therefore a new conversion.
    GlyphAtlas,
    /// Source media or decoder options; reopens the decoder and therefore a new conversion.
    SourceDecoder,
    /// Native surface or presentation mode; routed to the host, never to source reload.
    SurfaceRecreate,
    /// Changes that require the controller to restart; the caller owns the restart.
    ControllerRestart,
}

impl InvalidationClass {
    /// Every class, cheapest first.
    pub const ALL: [Self; 7] = [
        Self::UniformOnly,
        Self::SceneState,
        Self::Conversion,
        Self::GlyphAtlas,
        Self::SourceDecoder,
        Self::SurfaceRecreate,
        Self::ControllerRestart,
    ];

    /// Stable kebab-case name used by documentation, diagnostics and CLI output.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::UniformOnly => "uniform-only",
            Self::SceneState => "scene-state",
            Self::Conversion => "conversion",
            Self::GlyphAtlas => "glyph-atlas",
            Self::SourceDecoder => "source-decoder",
            Self::SurfaceRecreate => "surface-recreate",
            Self::ControllerRestart => "controller-restart",
        }
    }

    /// Parses a stable class name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|class| class.name() == name)
    }

    /// Whether the class needs replacement resources prepared before a swap, and is debounced.
    #[must_use]
    pub const fn is_costly(self) -> bool {
        !matches!(self, Self::UniformOnly | Self::SceneState)
    }

    const fn index(self) -> usize {
        self as usize
    }

    const fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

impl fmt::Display for InvalidationClass {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// A small set of invalidation classes.
#[derive(Clone, Copy, Default, Eq, Hash, PartialEq)]
pub struct InvalidationSet(u8);

impl InvalidationSet {
    /// The empty set.
    pub const EMPTY: Self = Self(0);

    /// Builds a set from classes.
    #[must_use]
    pub fn of(classes: &[InvalidationClass]) -> Self {
        let mut set = Self::EMPTY;
        for class in classes {
            set.insert(*class);
        }
        set
    }

    /// Adds a class.
    pub fn insert(&mut self, class: InvalidationClass) {
        self.0 |= class.bit();
    }

    /// Returns whether the class is present.
    #[must_use]
    pub const fn contains(self, class: InvalidationClass) -> bool {
        self.0 & class.bit() != 0
    }

    /// Returns whether no class is present.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns the union of two sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the intersection of two sets.
    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Iterates classes cheapest first.
    pub fn iter(self) -> impl Iterator<Item = InvalidationClass> {
        InvalidationClass::ALL
            .into_iter()
            .filter(move |class| self.contains(*class))
    }

    /// Adds the classes a class transitively forces: a new glyph atlas or a reopened decoder
    /// always needs a new conversion.
    #[must_use]
    pub fn closure(self) -> Self {
        let mut closed = self;
        if closed.contains(InvalidationClass::GlyphAtlas)
            || closed.contains(InvalidationClass::SourceDecoder)
        {
            closed.insert(InvalidationClass::Conversion);
        }
        closed
    }

    fn cheap(self) -> Self {
        Self::of(&[
            InvalidationClass::UniformOnly,
            InvalidationClass::SceneState,
        ])
        .intersection(self)
    }

    fn costly(self) -> Self {
        Self(self.0 & !self.cheap().0)
    }
}

impl fmt::Debug for InvalidationSet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_set().entries(self.iter()).finish()
    }
}

/// Identifies one committed effective settings revision.
///
/// `revision` is the settings controller's monotonic revision; `digest` is a caller-computed
/// digest of the effective values, recorded with every job for diagnostics.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SettingsFingerprint {
    revision: u64,
    digest: u64,
}

impl SettingsFingerprint {
    /// Creates a fingerprint for one committed settings revision.
    #[must_use]
    pub const fn new(revision: u64, digest: u64) -> Self {
        Self { revision, digest }
    }

    /// The committed settings revision.
    #[must_use]
    pub const fn revision(self) -> u64 {
        self.revision
    }

    /// The effective-value digest.
    #[must_use]
    pub const fn digest(self) -> u64 {
        self.digest
    }
}

/// Bounds for live invalidation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LiveInvalidationConfig {
    /// Quiet period after the latest costly change before costly work is due.
    pub debounce: Duration,
    /// Upper bound from the first pending costly change to its due time, so a refresh or slider
    /// storm cannot postpone preparation forever.
    pub max_wait: Duration,
    /// Maximum current (non-isolated) asynchronous jobs.
    pub max_jobs: usize,
    /// Maximum superseded non-cancelable jobs kept in isolation until they report.
    pub max_isolated: usize,
}

impl Default for LiveInvalidationConfig {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(150),
            max_wait: Duration::from_millis(600),
            max_jobs: 4,
            max_isolated: 2,
        }
    }
}

/// Explicit invalidation failures. No failure mutates the invalidator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvalidationError {
    /// The configuration bounds are zero or inconsistent.
    InvalidConfig,
    /// A change reported no invalidation class.
    EmptyChange,
    /// A settings change is not newer than the current revision; it must not overwrite it.
    StaleRevision { requested: u64, current: u64 },
    /// A replacement assignment generation is not newer than the current one.
    StaleGeneration {
        requested: Generation,
        current: Generation,
    },
    /// A job declared no input classes, so it could never be invalidated.
    EmptyDependencies,
    /// The current-job bound is reached.
    JobLimit,
    /// Starting a non-cancelable job could exceed the isolation bound if it were superseded.
    IsolationLimit,
    /// The epoch counter cannot advance without wrapping.
    Exhausted,
}

impl fmt::Display for InvalidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig => formatter.write_str("invalid live-invalidation bounds"),
            Self::EmptyChange => formatter.write_str("change reported no invalidation class"),
            Self::StaleRevision { requested, current } => write!(
                formatter,
                "settings revision {requested} is not newer than current revision {current}"
            ),
            Self::StaleGeneration { requested, current } => write!(
                formatter,
                "assignment generation {} is not newer than current generation {}",
                requested.value(),
                current.value()
            ),
            Self::EmptyDependencies => formatter.write_str("job declared no input classes"),
            Self::JobLimit => formatter.write_str("live job limit reached"),
            Self::IsolationLimit => {
                formatter.write_str("non-cancelable job isolation limit reached")
            }
            Self::Exhausted => formatter.write_str("invalidation epoch exhausted"),
        }
    }
}

impl std::error::Error for InvalidationError {}

/// Whether a job can stop promptly when superseded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cancelability {
    /// The job polls its cancellation token and stops promptly.
    Cooperative,
    /// The job cannot stop promptly; when superseded it is isolated until it reports.
    NonCancelable,
}

/// The inputs an asynchronous job captured when it started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JobStamp {
    assignment: Generation,
    settings: SettingsFingerprint,
    depends_on: InvalidationSet,
    epochs: [u64; 7],
}

impl JobStamp {
    /// The assignment generation the job was started for.
    #[must_use]
    pub const fn assignment(&self) -> Generation {
        self.assignment
    }

    /// The settings fingerprint the job was started with.
    #[must_use]
    pub const fn settings(&self) -> SettingsFingerprint {
        self.settings
    }

    /// The classes whose change supersedes the job.
    #[must_use]
    pub const fn depends_on(&self) -> InvalidationSet {
        self.depends_on
    }
}

/// A started asynchronous job. Return it through [`LiveInvalidator::complete_job`] or
/// [`LiveInvalidator::abandon_job`]; dropping it leaks its bounded slot until the assignment is
/// replaced.
#[derive(Debug)]
#[must_use = "a started job must be completed or abandoned to release its slot"]
pub struct JobTicket {
    id: u64,
    stamp: JobStamp,
    cancellation: Arc<CancellationToken>,
    cancelability: Cancelability,
}

impl JobTicket {
    /// The captured job inputs.
    #[must_use]
    pub const fn stamp(&self) -> &JobStamp {
        &self.stamp
    }

    /// The token the worker must poll; cancelled when the job is superseded.
    #[must_use]
    pub fn cancellation(&self) -> &Arc<CancellationToken> {
        &self.cancellation
    }

    /// Whether the job can stop promptly.
    #[must_use]
    pub const fn cancelability(&self) -> Cancelability {
        self.cancelability
    }
}

/// Why a completion was discarded instead of swapped in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscardReason {
    /// The assignment was replaced after the job started.
    StaleGeneration,
    /// A class the job depends on changed after the job started.
    Superseded(InvalidationClass),
    /// The job is not tracked (already completed, abandoned, or cleared by replacement).
    UnknownJob,
}

/// Result of returning a job's output.
#[derive(Debug, Eq, PartialEq)]
pub enum JobCompletion<T> {
    /// Inputs are still current; the caller may swap the prepared replacement in.
    Accepted(T),
    /// Inputs moved; the output was dropped and nothing may be swapped.
    Discarded(DiscardReason),
}

/// The executed plan for one validated change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidationPlan {
    classes: InvalidationSet,
    immediate: InvalidationSet,
    deferred: InvalidationSet,
    due_at: Option<Duration>,
    cancelled_jobs: usize,
    isolated_jobs: usize,
}

impl InvalidationPlan {
    /// Every class invalidated, including implied classes.
    #[must_use]
    pub const fn classes(&self) -> InvalidationSet {
        self.classes
    }

    /// Cheap classes the caller applies now (uniforms, scene state).
    #[must_use]
    pub const fn immediate(&self) -> InvalidationSet {
        self.immediate
    }

    /// Costly classes now pending; prepare replacements once [`LiveInvalidator::take_due`] says
    /// they are due, and swap only after an accepted completion.
    #[must_use]
    pub const fn deferred(&self) -> InvalidationSet {
        self.deferred
    }

    /// When pending costly work becomes due.
    #[must_use]
    pub const fn due_at(&self) -> Option<Duration> {
        self.due_at
    }

    /// Superseded cooperative jobs cancelled by this change.
    #[must_use]
    pub const fn cancelled_jobs(&self) -> usize {
        self.cancelled_jobs
    }

    /// Superseded non-cancelable jobs moved to isolation by this change.
    #[must_use]
    pub const fn isolated_jobs(&self) -> usize {
        self.isolated_jobs
    }

    /// Whether the host must recreate its surface; never a source reload.
    #[must_use]
    pub const fn surface_recreate(&self) -> bool {
        self.classes.contains(InvalidationClass::SurfaceRecreate)
    }

    /// Whether the caller must restart the controller.
    #[must_use]
    pub const fn controller_restart(&self) -> bool {
        self.classes.contains(InvalidationClass::ControllerRestart)
    }
}

#[derive(Debug)]
struct TrackedJob {
    id: u64,
    stamp: JobStamp,
    cancellation: Arc<CancellationToken>,
    cancelability: Cancelability,
    isolated: bool,
}

/// Executes invalidation plans and rejects stale asynchronous completions.
#[derive(Debug)]
pub struct LiveInvalidator {
    config: LiveInvalidationConfig,
    assignment: Generation,
    settings: SettingsFingerprint,
    epochs: [u64; 7],
    pending: InvalidationSet,
    first_pending_at: Option<Duration>,
    due_at: Option<Duration>,
    jobs: Vec<TrackedJob>,
    next_job: u64,
}

impl LiveInvalidator {
    /// Creates an invalidator for one active assignment and committed settings revision.
    pub fn new(
        config: LiveInvalidationConfig,
        assignment: Generation,
        settings: SettingsFingerprint,
    ) -> Result<Self, InvalidationError> {
        if config.max_jobs == 0 || config.max_wait < config.debounce {
            return Err(InvalidationError::InvalidConfig);
        }
        Ok(Self {
            config,
            assignment,
            settings,
            epochs: [0; 7],
            pending: InvalidationSet::EMPTY,
            first_pending_at: None,
            due_at: None,
            jobs: Vec::with_capacity(config.max_jobs + config.max_isolated),
            next_job: 0,
        })
    }

    /// The current assignment generation.
    #[must_use]
    pub const fn assignment(&self) -> Generation {
        self.assignment
    }

    /// The current committed settings fingerprint.
    #[must_use]
    pub const fn settings(&self) -> SettingsFingerprint {
        self.settings
    }

    /// Costly classes waiting for their debounce deadline.
    #[must_use]
    pub const fn pending(&self) -> InvalidationSet {
        self.pending
    }

    /// Current (non-isolated) tracked jobs.
    #[must_use]
    pub fn active_jobs(&self) -> usize {
        self.jobs.iter().filter(|job| !job.isolated).count()
    }

    /// Superseded non-cancelable jobs still isolated.
    #[must_use]
    pub fn isolated_jobs(&self) -> usize {
        self.jobs.iter().filter(|job| job.isolated).count()
    }

    /// Applies a committed settings change. The new fingerprint must be strictly newer than the
    /// current one; a stale editor revision is rejected without any state change.
    pub fn apply_settings(
        &mut self,
        settings: SettingsFingerprint,
        classes: InvalidationSet,
        now: Duration,
    ) -> Result<InvalidationPlan, InvalidationError> {
        if settings.revision <= self.settings.revision {
            return Err(InvalidationError::StaleRevision {
                requested: settings.revision,
                current: self.settings.revision,
            });
        }
        let plan = self.invalidate(classes, now)?;
        self.settings = settings;
        Ok(plan)
    }

    /// Invalidates classes without a settings change (source watch, seek, refresh scopes).
    pub fn invalidate(
        &mut self,
        classes: InvalidationSet,
        now: Duration,
    ) -> Result<InvalidationPlan, InvalidationError> {
        if classes.is_empty() {
            return Err(InvalidationError::EmptyChange);
        }
        let classes = classes.closure();
        let mut epochs = self.epochs;
        for class in classes.iter() {
            epochs[class.index()] = epochs[class.index()]
                .checked_add(1)
                .ok_or(InvalidationError::Exhausted)?;
        }
        // Validation is complete; execute.
        self.epochs = epochs;
        let (cancelled_jobs, isolated_jobs) =
            self.supersede(|stamp| !stamp.depends_on.intersection(classes).is_empty());
        let immediate = classes.cheap();
        let deferred = classes.costly();
        if !deferred.is_empty() {
            let first = *self.first_pending_at.get_or_insert(now);
            let trailing = now.saturating_add(self.config.debounce);
            let bound = first.saturating_add(self.config.max_wait);
            self.due_at = Some(trailing.min(bound));
            self.pending = self.pending.union(deferred);
        }
        Ok(InvalidationPlan {
            classes,
            immediate,
            deferred,
            due_at: self.due_at,
            cancelled_jobs,
            isolated_jobs,
        })
    }

    /// Returns pending costly classes once their debounce deadline has passed.
    pub fn take_due(&mut self, now: Duration) -> Option<InvalidationSet> {
        let due_at = self.due_at?;
        if now < due_at {
            return None;
        }
        let pending = self.pending;
        self.pending = InvalidationSet::EMPTY;
        self.first_pending_at = None;
        self.due_at = None;
        Some(pending)
    }

    /// Moves to a newer assignment generation. Every tracked job is superseded.
    pub fn replace_assignment(&mut self, assignment: Generation) -> Result<(), InvalidationError> {
        if assignment <= self.assignment {
            return Err(InvalidationError::StaleGeneration {
                requested: assignment,
                current: self.assignment,
            });
        }
        self.assignment = assignment;
        self.supersede(|_| true);
        Ok(())
    }

    /// Starts a job that depends on `depends_on`. Bounded by the current-job and isolation limits.
    pub fn begin_job(
        &mut self,
        depends_on: InvalidationSet,
        cancelability: Cancelability,
    ) -> Result<JobTicket, InvalidationError> {
        if depends_on.is_empty() {
            return Err(InvalidationError::EmptyDependencies);
        }
        if self.active_jobs() >= self.config.max_jobs {
            return Err(InvalidationError::JobLimit);
        }
        if cancelability == Cancelability::NonCancelable {
            let possible = self.isolated_jobs()
                + self
                    .jobs
                    .iter()
                    .filter(|job| {
                        !job.isolated && job.cancelability == Cancelability::NonCancelable
                    })
                    .count();
            if possible >= self.config.max_isolated {
                return Err(InvalidationError::IsolationLimit);
            }
        }
        let id = self.next_job;
        self.next_job = self
            .next_job
            .checked_add(1)
            .ok_or(InvalidationError::Exhausted)?;
        let stamp = JobStamp {
            assignment: self.assignment,
            settings: self.settings,
            depends_on,
            epochs: self.epochs,
        };
        let cancellation = Arc::new(CancellationToken::new());
        self.jobs.push(TrackedJob {
            id,
            stamp,
            cancellation: cancellation.clone(),
            cancelability,
            isolated: false,
        });
        Ok(JobTicket {
            id,
            stamp,
            cancellation,
            cancelability,
        })
    }

    /// Returns a job's output. The output is accepted only if the assignment generation and every
    /// class the job depends on are unchanged; otherwise it is dropped here.
    pub fn complete_job<T>(&mut self, ticket: JobTicket, output: T) -> JobCompletion<T> {
        let Some(position) = self.jobs.iter().position(|job| job.id == ticket.id) else {
            let reason = self
                .staleness(&ticket.stamp)
                .unwrap_or(DiscardReason::UnknownJob);
            return JobCompletion::Discarded(reason);
        };
        let job = self.jobs.swap_remove(position);
        match self.staleness(&job.stamp) {
            Some(reason) => JobCompletion::Discarded(reason),
            None if job.isolated => JobCompletion::Discarded(DiscardReason::UnknownJob),
            None => JobCompletion::Accepted(output),
        }
    }

    /// Releases a job that failed or stopped after cancellation without output.
    pub fn abandon_job(&mut self, ticket: JobTicket) {
        self.jobs.retain(|job| job.id != ticket.id);
    }

    /// Returns why a stamp is stale, or `None` while it is current.
    #[must_use]
    pub fn staleness(&self, stamp: &JobStamp) -> Option<DiscardReason> {
        if !stamp.assignment.is_current(self.assignment) {
            return Some(DiscardReason::StaleGeneration);
        }
        stamp
            .depends_on
            .iter()
            .find(|class| stamp.epochs[class.index()] != self.epochs[class.index()])
            .map(DiscardReason::Superseded)
    }

    fn supersede(&mut self, affected: impl Fn(&JobStamp) -> bool) -> (usize, usize) {
        let mut cancelled = 0;
        let mut isolated = 0;
        // A superseded cooperative job is cancelled and untracked: its ticket still carries its
        // stamp, so a late completion is reported stale, and its slot is free for the replacement.
        // A superseded non-cancelable job stays tracked, isolated, until it reports.
        self.jobs.retain_mut(|job| {
            if job.isolated || !affected(&job.stamp) {
                return true;
            }
            job.cancellation.cancel();
            match job.cancelability {
                Cancelability::Cooperative => {
                    cancelled += 1;
                    false
                }
                Cancelability::NonCancelable => {
                    job.isolated = true;
                    isolated += 1;
                    true
                }
            }
        });
        (cancelled, isolated)
    }
}
