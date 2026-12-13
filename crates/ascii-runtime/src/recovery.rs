//! Safe mode, crash-loop suppression and bounded component recovery.
//!
//! Pure policy with caller-supplied time: no process, file or window is touched here. A host
//! persists [`CrashHistory`] between launches and executes the [`RecoveryStep`]s it is given.

use std::collections::BTreeMap;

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

/// Durable crash record. A host persists `crashes_ms` and `autoload_suppressed`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CrashHistory {
    crashes_ms: Vec<u64>,
    autoload_suppressed: bool,
}

impl CrashHistory {
    #[must_use]
    pub fn from_persisted(crashes_ms: Vec<u64>, autoload_suppressed: bool) -> Self {
        let mut history = Self {
            crashes_ms,
            autoload_suppressed,
        };
        history.trim();
        history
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
