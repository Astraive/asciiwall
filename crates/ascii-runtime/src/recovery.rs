//! Safe mode, crash-loop suppression and bounded component recovery.
//!
//! Policy with caller-supplied time. A host persists [`CrashHistory`] between launches through
//! [`CrashHistoryStore`] (a small bounded file replaced atomically) and executes the
//! [`RecoveryStep`]s it is given through [`RecoveryRunner`] and its own [`RecoveryTarget`]. No
//! process or window is touched here.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Why the application started in safe mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SafeModeReason {
    /// `--safe-mode` was passed.
    CliFlag,
    /// Repeated host crashes suppressed autoload.
    CrashLoop,
}

/// Preview fallback used in safe mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewFallback {
    /// The default GPU/CPU preview with no effects.
    SafeDefault,
}

/// What safe mode turns off or forces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SafeModePlan {
    pub load_last_wallpaper: bool,
    pub observer_feeds: bool,
    pub online_catalog: bool,
    pub basic_ui: bool,
    pub preview: PreviewFallback,
}

impl SafeModePlan {
    pub const SAFE: Self = Self {
        load_last_wallpaper: false,
        observer_feeds: false,
        online_catalog: false,
        basic_ui: true,
        preview: PreviewFallback::SafeDefault,
    };

    /// Everything on, the normal-start plan.
    pub const NORMAL: Self = Self {
        load_last_wallpaper: true,
        observer_feeds: true,
        online_catalog: true,
        basic_ui: false,
        preview: PreviewFallback::SafeDefault,
    };
}

/// Crash-loop limits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CrashPolicy {
    pub max_crashes: u32,
    pub window_ms: u64,
}

impl Default for CrashPolicy {
    fn default() -> Self {
        Self {
            max_crashes: 3,
            window_ms: 10 * 60 * 1000,
        }
    }
}

const MAX_HISTORY: usize = 16;

/// Largest crash-history record accepted from disk.
pub const MAX_CRASH_RECORD_BYTES: usize = 1024;
/// File name of the persisted crash history inside the application's data directory.
pub const CRASH_HISTORY_FILE: &str = "crash-history.txt";
const CRASH_RECORD_HEADER: &str = "asciiwall-crash-history v1";

/// Durable crash record. A host persists `crashes_ms`, `autoload_suppressed` and an in-progress
/// run marker, so a process that dies without a clean exit is counted on the next launch.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CrashHistory {
    crashes_ms: Vec<u64>,
    autoload_suppressed: bool,
    running_since_ms: Option<u64>,
}

/// A persisted crash history that is not a valid record. Hosts treat it as suppression: an
/// unreadable history must not let a crash loop bypass safe mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrashRecordError {
    TooLarge,
    Malformed,
}

impl fmt::Display for CrashRecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => "crash history record exceeds its size limit",
            Self::Malformed => "crash history record is malformed",
        })
    }
}

impl std::error::Error for CrashRecordError {}

impl CrashHistory {
    #[must_use]
    pub fn from_persisted(crashes_ms: Vec<u64>, autoload_suppressed: bool) -> Self {
        let mut history = Self {
            crashes_ms,
            autoload_suppressed,
            running_since_ms: None,
        };
        history.trim();
        history
    }

    /// The safe default for an unreadable record: autoload suppressed until the user repairs.
    #[must_use]
    pub fn unreadable() -> Self {
        Self::from_persisted(Vec::new(), true)
    }

    /// Serializes the record: a fixed header and three `key=value` lines, no free text.
    #[must_use]
    pub fn to_record(&self) -> String {
        let crashes: Vec<String> = self.crashes_ms.iter().map(u64::to_string).collect();
        format!(
            "{CRASH_RECORD_HEADER}\nsuppressed={}\nrunning={}\ncrashes={}\n",
            u8::from(self.autoload_suppressed),
            self.running_since_ms
                .map_or_else(|| "-".to_owned(), |at| at.to_string()),
            crashes.join(",")
        )
    }

    /// Parses a record written by [`Self::to_record`]. Unknown keys, duplicate keys, more than
    /// the bounded number of crashes and oversized input are rejected rather than repaired.
    pub fn parse_record(text: &str) -> Result<Self, CrashRecordError> {
        if text.len() > MAX_CRASH_RECORD_BYTES {
            return Err(CrashRecordError::TooLarge);
        }
        let mut lines = text.lines();
        if lines.next() != Some(CRASH_RECORD_HEADER) {
            return Err(CrashRecordError::Malformed);
        }
        let (mut suppressed, mut running, mut crashes) = (None, None, None);
        for line in lines {
            let (key, value) = line.split_once('=').ok_or(CrashRecordError::Malformed)?;
            let slot = match key {
                "suppressed" => &mut suppressed,
                "running" => &mut running,
                "crashes" => &mut crashes,
                _ => return Err(CrashRecordError::Malformed),
            };
            if slot.replace(value).is_some() {
                return Err(CrashRecordError::Malformed);
            }
        }
        let suppressed = match suppressed {
            Some("0") => false,
            Some("1") => true,
            _ => return Err(CrashRecordError::Malformed),
        };
        let running = match running.ok_or(CrashRecordError::Malformed)? {
            "-" => None,
            value => Some(value.parse().map_err(|_| CrashRecordError::Malformed)?),
        };
        let crashes = crashes.ok_or(CrashRecordError::Malformed)?;
        let crashes_ms = if crashes.is_empty() {
            Vec::new()
        } else {
            crashes
                .split(',')
                .map(|value| value.parse().map_err(|_| CrashRecordError::Malformed))
                .collect::<Result<Vec<u64>, _>>()?
        };
        if crashes_ms.len() > MAX_HISTORY {
            return Err(CrashRecordError::Malformed);
        }
        Ok(Self {
            crashes_ms,
            autoload_suppressed: suppressed,
            running_since_ms: running,
        })
    }

    /// Marks a host run as in progress. Persist the history before loading the wallpaper.
    pub fn begin_run(&mut self, now_ms: u64) {
        self.running_since_ms = Some(now_ms);
    }

    /// The run ended cleanly (or its failure was already recorded).
    pub fn end_run(&mut self) {
        self.running_since_ms = None;
    }

    /// When the last run started, if it never ended cleanly.
    #[must_use]
    pub const fn running_since_ms(&self) -> Option<u64> {
        self.running_since_ms
    }

    /// At launch: a run marker left behind means the previous host process died without a
    /// clean exit (crash, forced kill, power loss). That is one host crash. Returns whether one
    /// was recorded.
    pub fn recover_unclean_exit(&mut self, now_ms: u64, policy: CrashPolicy) -> bool {
        if self.running_since_ms.take().is_some() {
            self.record_crash(now_ms, policy);
            true
        } else {
            false
        }
    }

    #[must_use]
    pub fn crashes_ms(&self) -> &[u64] {
        &self.crashes_ms
    }

    #[must_use]
    pub const fn autoload_suppressed(&self) -> bool {
        self.autoload_suppressed
    }

    fn trim(&mut self) {
        if self.crashes_ms.len() > MAX_HISTORY {
            let excess = self.crashes_ms.len() - MAX_HISTORY;
            self.crashes_ms.drain(..excess);
        }
    }

    /// Records a host crash; opens suppression when the policy limit is reached in its window.
    pub fn record_crash(&mut self, now_ms: u64, policy: CrashPolicy) {
        self.crashes_ms.push(now_ms);
        self.trim();
        let recent = self
            .crashes_ms
            .iter()
            .filter(|at| now_ms.saturating_sub(**at) <= policy.window_ms)
            .count();
        if recent >= policy.max_crashes as usize {
            self.autoload_suppressed = true;
        }
    }

    /// The user chose repair: clears the history and the suppression.
    pub fn repair(&mut self) {
        self.crashes_ms.clear();
        self.autoload_suppressed = false;
    }
}

/// Bounded file persistence for [`CrashHistory`] in a host-chosen data directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CrashHistoryStore {
    path: PathBuf,
}

impl CrashHistoryStore {
    /// The history file inside `directory` (for example the application's data root).
    #[must_use]
    pub fn in_dir(directory: &Path) -> Self {
        Self {
            path: directory.join(CRASH_HISTORY_FILE),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads the history. A missing file is an empty history; an oversized, unreadable or
    /// malformed one is an error the caller must treat as [`CrashHistory::unreadable`].
    pub fn load(&self) -> Result<CrashHistory, CrashRecordError> {
        match fs::metadata(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(CrashHistory::default());
            }
            Err(_) => return Err(CrashRecordError::Malformed),
            Ok(metadata) if metadata.len() > MAX_CRASH_RECORD_BYTES as u64 => {
                return Err(CrashRecordError::TooLarge);
            }
            Ok(_) => {}
        }
        let text = fs::read_to_string(&self.path).map_err(|_| CrashRecordError::Malformed)?;
        CrashHistory::parse_record(&text)
    }

    /// Replaces the record atomically (write a sibling, then rename over the old file).
    pub fn save(&self, history: &CrashHistory) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let staging = self.path.with_extension("txt.tmp");
        fs::write(&staging, history.to_record())?;
        fs::rename(&staging, &self.path)
    }
}

/// Startup decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StartupDecision {
    pub safe_mode: Option<SafeModeReason>,
    pub autoload_suppressed: bool,
    pub plan: SafeModePlan,
}

/// Decides how to start. Suppression persists until [`CrashHistory::repair`], so a crash loop
/// cannot be bypassed by relaunching.
#[must_use]
pub fn decide_startup(cli_safe_mode: bool, history: &CrashHistory) -> StartupDecision {
    let reason = if cli_safe_mode {
        Some(SafeModeReason::CliFlag)
    } else if history.autoload_suppressed() {
        Some(SafeModeReason::CrashLoop)
    } else {
        None
    };
    StartupDecision {
        safe_mode: reason,
        autoload_suppressed: history.autoload_suppressed(),
        plan: if reason.is_some() {
            SafeModePlan::SAFE
        } else {
            SafeModePlan::NORMAL
        },
    }
}

/// A restartable component. Recovery recreates only the one that failed.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Component {
    Host,
    Decoder,
    Renderer,
    Observer,
    Catalog,
}

/// One recovery step, in execution order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryStep {
    PauseAssignment,
    RevealSafeBackground,
    CancelObsoleteWork,
    InvalidateGeneration,
    Recreate(Component),
}

/// Backoff and circuit-breaker limits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveryPolicy {
    pub max_attempts: u32,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for RecoveryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_backoff_ms: 250,
            max_backoff_ms: 8_000,
        }
    }
}

/// Outcome of a component failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecoveryDecision {
    Retry {
        steps: Vec<RecoveryStep>,
        retry_at_ms: u64,
    },
    /// The circuit breaker is open: stop, keep the safe background, and explain.
    Stopped { explanation: String },
}

/// Per-component bounded recovery with a circuit breaker.
#[derive(Debug)]
pub struct RecoveryController {
    policy: RecoveryPolicy,
    attempts: BTreeMap<Component, u32>,
    open: BTreeMap<Component, ()>,
}

impl RecoveryController {
    #[must_use]
    pub fn new(policy: RecoveryPolicy) -> Self {
        Self {
            policy,
            attempts: BTreeMap::new(),
            open: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn breaker_open(&self, component: Component) -> bool {
        self.open.contains_key(&component)
    }

    /// Handles a failure of `component`.
    pub fn on_failure(&mut self, component: Component, now_ms: u64) -> RecoveryDecision {
        if self.breaker_open(component) {
            return self.stopped(component);
        }
        let attempts = self.attempts.entry(component).or_insert(0);
        if *attempts >= self.policy.max_attempts {
            self.open.insert(component, ());
            return self.stopped(component);
        }
        let backoff = self
            .policy
            .initial_backoff_ms
            .saturating_mul(1u64 << (*attempts).min(20))
            .min(self.policy.max_backoff_ms);
        *attempts += 1;
        RecoveryDecision::Retry {
            steps: vec![
                RecoveryStep::PauseAssignment,
                RecoveryStep::RevealSafeBackground,
                RecoveryStep::CancelObsoleteWork,
                RecoveryStep::InvalidateGeneration,
                RecoveryStep::Recreate(component),
            ],
            retry_at_ms: now_ms.saturating_add(backoff),
        }
    }

    fn stopped(&self, component: Component) -> RecoveryDecision {
        RecoveryDecision::Stopped {
            explanation: format!(
                "{component:?} failed {} times; automatic recovery stopped. The safe background stays visible until you choose repair.",
                self.policy.max_attempts
            ),
        }
    }

    /// A recreated component stayed healthy.
    pub fn on_healthy(&mut self, component: Component) {
        if !self.breaker_open(component) {
            self.attempts.remove(&component);
        }
    }

    /// The user chose repair: closes the breaker.
    pub fn repair(&mut self, component: Component) {
        self.attempts.remove(&component);
        self.open.remove(&component);
    }
}

/// Executes one [`RecoveryStep`] against the live host. Implemented by the host that owns the
/// failed component; only that component is recreated.
pub trait RecoveryTarget {
    type Error;

    fn execute(&mut self, step: RecoveryStep) -> Result<(), Self::Error>;
}

/// What a recovery call did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecoveryProgress {
    /// The containment steps ran; the component is recreated at `retry_at_ms`.
    Scheduled {
        component: Component,
        retry_at_ms: u64,
    },
    /// The component was recreated; report [`RecoveryRunner::healthy`] once it stays healthy.
    Recreated(Component),
    /// The circuit breaker is open: automatic recovery stopped; show the explanation.
    Stopped {
        component: Component,
        explanation: String,
    },
}

/// Drives [`RecoveryController`] decisions against a [`RecoveryTarget`]: containment steps run
/// at once (pause the assignment, reveal the safe background, cancel obsolete work, invalidate
/// the generation), recreation of only the failed component runs after the bounded backoff, and
/// a failed recreation counts as another failure.
#[derive(Debug)]
pub struct RecoveryRunner {
    controller: RecoveryController,
    scheduled: BTreeMap<Component, u64>,
    stopped: BTreeMap<Component, String>,
}

impl RecoveryRunner {
    #[must_use]
    pub fn new(policy: RecoveryPolicy) -> Self {
        Self {
            controller: RecoveryController::new(policy),
            scheduled: BTreeMap::new(),
            stopped: BTreeMap::new(),
        }
    }

    /// Whether `component` is waiting for its recreation deadline.
    #[must_use]
    pub fn is_scheduled(&self, component: Component) -> bool {
        self.scheduled.contains_key(&component)
    }

    /// The explanation shown while `component`'s breaker is open.
    #[must_use]
    pub fn stopped(&self, component: Component) -> Option<&str> {
        self.stopped.get(&component).map(String::as_str)
    }

    /// Reports a failure of `component` and runs its containment steps now. A failure reported
    /// while a recreation is already scheduled does not add another attempt.
    pub fn fail<T: RecoveryTarget>(
        &mut self,
        component: Component,
        now_ms: u64,
        target: &mut T,
    ) -> Result<RecoveryProgress, T::Error> {
        if let Some(retry_at_ms) = self.scheduled.get(&component) {
            return Ok(RecoveryProgress::Scheduled {
                component,
                retry_at_ms: *retry_at_ms,
            });
        }
        match self.controller.on_failure(component, now_ms) {
            RecoveryDecision::Retry { steps, retry_at_ms } => {
                for step in steps {
                    if !matches!(step, RecoveryStep::Recreate(_)) {
                        target.execute(step)?;
                    }
                }
                self.scheduled.insert(component, retry_at_ms);
                Ok(RecoveryProgress::Scheduled {
                    component,
                    retry_at_ms,
                })
            }
            RecoveryDecision::Stopped { explanation } => {
                // Keep the safe background: contain once more, never recreate.
                target.execute(RecoveryStep::PauseAssignment)?;
                target.execute(RecoveryStep::RevealSafeBackground)?;
                self.stopped.insert(component, explanation.clone());
                Ok(RecoveryProgress::Stopped {
                    component,
                    explanation,
                })
            }
        }
    }

    /// Recreates every component whose backoff elapsed. A failed recreation is a new failure.
    pub fn poll<T: RecoveryTarget>(
        &mut self,
        now_ms: u64,
        target: &mut T,
    ) -> Result<Vec<RecoveryProgress>, T::Error> {
        let due: Vec<Component> = self
            .scheduled
            .iter()
            .filter(|(_, at)| now_ms >= **at)
            .map(|(component, _)| *component)
            .collect();
        let mut progress = Vec::with_capacity(due.len());
        for component in due {
            self.scheduled.remove(&component);
            match target.execute(RecoveryStep::Recreate(component)) {
                Ok(()) => progress.push(RecoveryProgress::Recreated(component)),
                Err(_) => progress.push(self.fail(component, now_ms, target)?),
            }
        }
        Ok(progress)
    }

    /// A recreated component stayed healthy: its attempt budget resets.
    pub fn healthy(&mut self, component: Component) {
        if !self.scheduled.contains_key(&component) {
            self.controller.on_healthy(component);
        }
    }

    /// The user chose repair: the breaker closes and recovery may run again.
    pub fn repair(&mut self, component: Component) {
        self.controller.repair(component);
        self.stopped.remove(&component);
        self.scheduled.remove(&component);
    }
}

/// Kind of stored item, for cache clearing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoredKind {
    /// A user's original media or package.
    Original,
    /// Regenerable cache.
    Cache,
}

/// Names of the items a cache clear may remove. Originals are never selected.
#[must_use]
pub fn plan_cache_clear<'a>(items: &[(&'a str, StoredKind)]) -> Vec<&'a str> {
    items
        .iter()
        .filter(|(_, kind)| *kind == StoredKind::Cache)
        .map(|(name, _)| *name)
        .collect()
}

/// Control paths for stopping the app.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Control {
    TrayMenu,
    RelaunchSettings,
    CliStop,
    CliQuit,
}

/// Controls that remain reachable. Without a tray, relaunch and CLI stop/quit still work.
#[must_use]
pub fn available_controls(tray_available: bool) -> Vec<Control> {
    let mut controls = Vec::new();
    if tray_available {
        controls.push(Control::TrayMenu);
    }
    controls.extend([
        Control::RelaunchSettings,
        Control::CliStop,
        Control::CliQuit,
    ]);
    controls
}
