//! Bounded, deterministic local rule evaluation (INT-003).
//!
//! Rules consume normalized local signals and produce typed [`Intent`]s, never callbacks. The
//! action allowlist is closed: effect-parameter update, local preset switch, named pause reason and
//! local playlist entry. Package installation, OS settings, URLs, arbitrary files, shell commands
//! and permission grants are unrepresentable, and [`parse_rule`] rejects them by name.
//!
//! # Evaluation order
//!
//! 1. Hard safety constraints (any [`PauseReason`] supplied as safety) suppress every rule action.
//! 2. An explicit user pause suppresses every rule action next.
//! 3. Matching rules are ranked user origin before package origin, then higher priority, then
//!    lower stable ID. The first rule to claim an action slot wins; later claimants are overridden.
//! 4. Manually locked parameters override every rule, including user rules.
//!
//! Signals are collected into a canonical map, so arrival order within a step cannot change the
//! result; conflicting samples for one signal are treated as unknown. A missing or unsupported
//! signal evaluates to [`Tri::Unknown`], which never matches (neutral). Each step is bounded by
//! [`RuleLimits`]: passes, condition evaluations and emitted actions. A rule fires at most once per
//! step and then waits for its cooldown, so feedback loops cannot self-trigger unboundedly.
//!
//! # Privacy and export
//!
//! Package rules are scene-only visual suggestions: only parameter updates conditioned on pointer
//! or button signals. Schedules (time), application matches and machine state are user-local and
//! excluded by [`RuleSet::portable_export`]. The inspector snapshot reports signal kinds and
//! outcomes only, never application identifiers, titles or typed content.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::power::PauseReason;

/// Normalized local signal kinds. Idle is only supplied by hosts that support it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalKind {
    /// Wall-clock minute of day (`Level`, 0..1440). User-local only.
    Time,
    /// Pointer proximity or activity.
    Pointer,
    /// Pointer button state.
    Button,
    /// Estimated window coverage in permille.
    WindowCoverage,
    /// A fullscreen application is present.
    Fullscreen,
    /// Power source or battery state.
    Power,
    /// User idle seconds, only where supported.
    Idle,
    /// Selected local application identifier. User-local only.
    Application,
}

impl SignalKind {
    /// Whether the signal describes the machine or schedule rather than the scene.
    #[must_use]
    pub const fn is_machine_specific(self) -> bool {
        !matches!(self, Self::Pointer | Self::Button)
    }
}

/// One normalized signal reading.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum SignalValue {
    /// A boolean state.
    Bool(bool),
    /// A bounded numeric level.
    Level(u32),
    /// A normalized local application identifier.
    App(String),
}

/// Three-valued condition outcome. `Unknown` is neutral and never matches.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum Tri {
    /// The condition holds.
    True,
    /// The condition does not hold.
    False,
    /// The signal is missing, conflicting, unsupported or of the wrong type.
    Unknown,
}

/// A comparison against one signal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Test {
    /// Boolean signal equals the value.
    Is {
        /// Expected state.
        value: bool,
    },
    /// Level is at least the bound.
    AtLeast {
        /// Inclusive lower bound.
        bound: u32,
    },
    /// Level is at most the bound.
    AtMost {
        /// Inclusive upper bound.
        bound: u32,
    },
    /// Level lies in the inclusive range; `start > end` wraps (overnight ranges).
    Between {
        /// Range start.
        start: u32,
        /// Range end.
        end: u32,
    },
    /// Application identifier equals the selected local identifier.
    AppIs {
        /// Normalized identifier.
        id: String,
    },
}

/// A single bounded condition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    /// Signal inspected.
    pub signal: SignalKind,
    /// Comparison applied.
    pub test: Test,
}

impl Condition {
    fn evaluate(&self, signals: &SignalSet) -> Tri {
        let Some(value) = signals.get(self.signal) else {
            return Tri::Unknown;
        };
        match (&self.test, value) {
            (Test::Is { value: want }, SignalValue::Bool(have)) => tri(want == have),
            (Test::AtLeast { bound }, SignalValue::Level(have)) => tri(have >= bound),
            (Test::AtMost { bound }, SignalValue::Level(have)) => tri(have <= bound),
            (Test::Between { start, end }, SignalValue::Level(have)) => tri(if start <= end {
                have >= start && have <= end
            } else {
                have >= start || have <= end
            }),
            (Test::AppIs { id }, SignalValue::App(have)) => tri(id == have),
            _ => Tri::Unknown,
        }
    }
}

const fn tri(value: bool) -> Tri {
    if value { Tri::True } else { Tri::False }
}

/// Allowlisted rule action. This enum is closed by design.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// Set a local effect parameter (milli-units).
    SetParameter {
        /// Parameter key.
        key: String,
        /// New value.
        value: i32,
    },
    /// Switch to a local preset.
    SwitchPreset {
        /// Preset identifier.
        preset: String,
    },
    /// Pause an assignment with a named reason.
    Pause {
        /// Reason name.
        reason: String,
    },
    /// Choose an entry of a local playlist.
    SelectPlaylistEntry {
        /// Playlist identifier.
        playlist: String,
        /// Entry index.
        index: u32,
    },
}

impl Action {
    fn slot(&self) -> String {
        match self {
            Self::SetParameter { key, .. } => format!("param:{key}"),
            Self::SwitchPreset { .. } => "preset".to_owned(),
            Self::Pause { reason } => format!("pause:{reason}"),
            Self::SelectPlaylistEntry { playlist, .. } => format!("playlist:{playlist}"),
        }
    }

    fn identifiers(&self) -> Vec<&str> {
        match self {
            Self::SetParameter { key, .. } => vec![key],
            Self::SwitchPreset { preset } => vec![preset],
            Self::Pause { reason } => vec![reason],
            Self::SelectPlaylistEntry { playlist, .. } => vec![playlist],
        }
    }
}

const ACTION_ALLOWLIST: [&str; 4] = [
    "set_parameter",
    "switch_preset",
    "pause",
    "select_playlist_entry",
];

/// Where a rule came from; it determines scope and precedence.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub enum RuleOrigin {
    /// User-authored, machine-local rule. Outranks package rules.
    User,
    /// Package-declared scene suggestion (least privilege, the default).
    #[default]
    Package,
}

/// A rule definition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Stable identifier (`[a-z0-9._-]`, at most 64 bytes).
    pub id: String,
    /// Disabled rules are neutral.
    pub enabled: bool,
    /// Origin, assigned by the loader and never read from package data.
    #[serde(skip)]
    pub origin: RuleOrigin,
    /// Primary trigger condition.
    pub trigger: Condition,
    /// Additional conditions, all of which must hold.
    #[serde(default)]
    pub conditions: Vec<Condition>,
    /// Higher priority wins.
    pub priority: i32,
    /// Minimum monotonic milliseconds between firings.
    pub cooldown_ms: u64,
    /// Allowlisted action.
    pub action: Action,
}

/// Evaluation and validation ceilings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuleLimits {
    /// Maximum rules held.
    pub max_rules: usize,
    /// Maximum extra conditions per rule.
    pub max_conditions: usize,
    /// Maximum feedback passes per step.
    pub max_passes: usize,
    /// Maximum condition evaluations per step.
    pub max_condition_evaluations: usize,
    /// Maximum actions emitted per step.
    pub max_actions: usize,
    /// Maximum cooldown in milliseconds.
    pub max_cooldown_ms: u64,
}

impl Default for RuleLimits {
    fn default() -> Self {
        Self {
            max_rules: 64,
            max_conditions: 8,
            max_passes: 4,
            max_condition_evaluations: 512,
            max_actions: 8,
            max_cooldown_ms: 24 * 60 * 60 * 1000,
        }
    }
}

/// Validation failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuleError {
    /// The action kind is not on the allowlist (installs, URLs, files, shell, permissions...).
    ForbiddenAction(String),
    /// The rule is malformed.
    Invalid(String),
    /// An identifier is empty, too long or has disallowed characters.
    InvalidIdentifier,
    /// A rule with this ID exists.
    DuplicateId,
    /// The rule-count or condition-count bound was exceeded.
    LimitExceeded,
    /// A package rule used a machine-specific signal or a non-visual action.
    PackageScope,
}

impl core::fmt::Display for RuleError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::ForbiddenAction(kind) => write!(f, "forbidden rule action: {kind}"),
            Self::Invalid(why) => write!(f, "invalid rule: {why}"),
            Self::InvalidIdentifier => f.write_str("invalid rule identifier"),
            Self::DuplicateId => f.write_str("duplicate rule id"),
            Self::LimitExceeded => f.write_str("rule limit exceeded"),
            Self::PackageScope => f.write_str("package rules are limited to scene suggestions"),
        }
    }
}

impl std::error::Error for RuleError {}

/// Whether `value` is a normalized identifier: 1..=64 bytes of `[a-z0-9._-]`, not dotted-relative.
#[must_use]
pub fn is_valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !value.starts_with('.')
        && !value.contains("..")
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

/// Parses one rule from JSON, rejecting actions outside the allowlist, then stamps its origin.
///
/// # Errors
/// [`RuleError::ForbiddenAction`] for unknown action kinds, [`RuleError::Invalid`] for other
/// malformed data (unknown fields such as `url` or `command` included).
pub fn parse_rule(json: &str, origin: RuleOrigin) -> Result<Rule, RuleError> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|_| RuleError::Invalid("not json".to_owned()))?;
    let kind = value
        .get("action")
        .and_then(|a| a.get("kind"))
        .and_then(|k| k.as_str());
    match kind {
        Some(kind) if ACTION_ALLOWLIST.contains(&kind) => {}
        Some(kind) => {
            return Err(RuleError::ForbiddenAction(kind.chars().take(32).collect()));
        }
        None => return Err(RuleError::Invalid("missing action kind".to_owned())),
    }
    let mut rule: Rule = serde_json::from_value(value)
        .map_err(|_| RuleError::Invalid("unrecognized rule shape".to_owned()))?;
    rule.origin = origin;
    Ok(rule)
}

/// Canonical, arrival-order-independent signal readings for one evaluation step.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SignalSet {
    values: BTreeMap<SignalKind, Option<SignalValue>>,
}

impl SignalSet {
    /// Builds the set; differing samples for one signal collapse to unknown.
    #[must_use]
    pub fn from_samples(samples: impl IntoIterator<Item = (SignalKind, SignalValue)>) -> Self {
        let mut set = Self::default();
        for (kind, value) in samples {
            set.merge(kind, value);
        }
        set
    }

    fn merge(&mut self, kind: SignalKind, value: SignalValue) {
        match self.values.get(&kind) {
            None => {
                self.values.insert(kind, Some(value));
            }
            Some(Some(existing)) if *existing == value => {}
            Some(_) => {
                self.values.insert(kind, None);
            }
        }
    }

    fn get(&self, kind: SignalKind) -> Option<&SignalValue> {
        self.values.get(&kind).and_then(Option::as_ref)
    }
}

/// Non-rule constraints for one step.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Constraints {
    /// Active hard safety reasons; any entry suppresses all rule actions.
    pub hard_safety: BTreeSet<PauseReason>,
    /// Explicit user pause.
    pub user_pause: bool,
    /// Parameter keys the user set manually; rules cannot change them.
    pub manual_locks: BTreeSet<String>,
}

/// Why an action did not take effect.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub enum Override {
    /// A hard safety constraint is active.
    HardSafety(#[serde(serialize_with = "serialize_reason")] PauseReason),
    /// The user paused.
    UserPause,
    /// The user manually locked this parameter.
    ManualLock(String),
    /// A higher-ranked rule claimed the same action slot.
    HigherRule(String),
    /// A step budget ran out.
    BudgetExhausted,
}

/// A typed intent for the host, carrying its origin. Intents are idempotent per slot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Intent {
    /// Rule that produced it.
    pub rule_id: String,
    /// Origin of that rule.
    pub origin: RuleOrigin,
    /// The action.
    pub action: Action,
}

/// Per-rule outcome shown in the inspector.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub enum RuleStatus {
    /// Rule disabled (neutral).
    Disabled,
    /// A condition was unknown, so the rule is neutral.
    Unknown,
    /// A condition was false.
    NotMatched,
    /// Matched but still within its cooldown.
    CoolingDown,
    /// Matched and its action was emitted.
    Chosen,
    /// Matched but the action equals the already-applied state.
    Redundant,
    /// Matched but was overridden.
    Overridden(Override),
}

/// Inspector row for one rule. Reports signal kinds and outcomes only.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RuleReport {
    /// Rule ID.
    pub rule_id: String,
    /// Final status in this step.
    pub status: RuleStatus,
    /// Active-condition outcomes in trigger-then-conditions order.
    pub conditions: Vec<(SignalKind, Tri)>,
}

/// Evaluation snapshot for the inspector (no private content).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct EvaluationSnapshot {
    /// Step counter.
    pub step: u64,
    /// Monotonic time of the evaluation.
    pub at_ms: u64,
    /// Per-rule reports in rank order.
    pub rules: Vec<RuleReport>,
    /// First chosen action.
    pub chosen: Option<Intent>,
    /// Constraint that overrode matching rules, if any.
    pub overriding: Option<Override>,
    /// Feedback passes used.
    pub passes: usize,
    /// Whether a budget stopped evaluation early.
    pub budget_exhausted: bool,
}

/// Result of one evaluation step.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Evaluation {
    /// Intents to apply, in rank order.
    pub intents: Vec<Intent>,
    /// Inspector snapshot.
    pub snapshot: EvaluationSnapshot,
}

/// Rule storage plus cooldown/applied state.
#[derive(Debug)]
pub struct RuleSet {
    limits: RuleLimits,
    rules: BTreeMap<String, Rule>,
    last_fired_ms: BTreeMap<String, u64>,
    applied: BTreeMap<String, Action>,
    step: u64,
    last: EvaluationSnapshot,
}

impl RuleSet {
    /// Creates an empty set.
    #[must_use]
    pub fn new(limits: RuleLimits) -> Self {
        Self {
            limits,
            rules: BTreeMap::new(),
            last_fired_ms: BTreeMap::new(),
            applied: BTreeMap::new(),
            step: 0,
            last: EvaluationSnapshot::default(),
        }
    }

    /// Validates and adds a rule.
    ///
    /// # Errors
    /// See [`RuleError`].
    pub fn add(&mut self, rule: Rule) -> Result<(), RuleError> {
        if !is_valid_identifier(&rule.id)
            || rule
                .action
                .identifiers()
                .iter()
                .any(|id| !is_valid_identifier(id))
        {
            return Err(RuleError::InvalidIdentifier);
        }
        if rule.conditions.len() > self.limits.max_conditions
            || rule.cooldown_ms > self.limits.max_cooldown_ms
            || self.rules.len() >= self.limits.max_rules
        {
            return Err(RuleError::LimitExceeded);
        }
        for condition in core::iter::once(&rule.trigger).chain(&rule.conditions) {
            if let Test::AppIs { id } = &condition.test
                && !is_valid_identifier(id)
            {
                return Err(RuleError::InvalidIdentifier);
            }
        }
        if rule.origin == RuleOrigin::Package
            && (!matches!(rule.action, Action::SetParameter { .. })
                || core::iter::once(&rule.trigger)
                    .chain(&rule.conditions)
                    .any(|c| c.signal.is_machine_specific()))
        {
            return Err(RuleError::PackageScope);
        }
        if self.rules.contains_key(&rule.id) {
            return Err(RuleError::DuplicateId);
        }
        self.rules.insert(rule.id.clone(), rule);
        Ok(())
    }

    /// Removes package-origin rules (for example on package unload) and their state.
    pub fn remove_package_rules(&mut self) {
        let ids: Vec<String> = self
            .rules
            .values()
            .filter(|r| r.origin == RuleOrigin::Package)
            .map(|r| r.id.clone())
            .collect();
        for id in ids {
            self.rules.remove(&id);
            self.last_fired_ms.remove(&id);
        }
    }

    /// The portable export: package-origin scene rules only. User schedules and application
    /// matches never appear.
    #[must_use]
    pub fn portable_export(&self) -> Vec<Rule> {
        self.rules
            .values()
            .filter(|r| r.origin == RuleOrigin::Package)
            .cloned()
            .collect()
    }

    /// The most recent inspector snapshot.
    #[must_use]
    pub const fn snapshot(&self) -> &EvaluationSnapshot {
        &self.last
    }

    /// Evaluates one step with no feedback signals.
    pub fn evaluate(
        &mut self,
        now_ms: u64,
        signals: &SignalSet,
        constraints: &Constraints,
    ) -> Evaluation {
        self.evaluate_with_feedback(now_ms, signals, constraints, &mut |_| Vec::new())
    }

    /// Evaluates one step; `feedback` reports signal changes caused by an emitted action, which
    /// are re-evaluated in a further pass up to [`RuleLimits::max_passes`].
    pub fn evaluate_with_feedback(
        &mut self,
        now_ms: u64,
        signals: &SignalSet,
        constraints: &Constraints,
        feedback: &mut dyn FnMut(&Action) -> Vec<(SignalKind, SignalValue)>,
    ) -> Evaluation {
        self.step += 1;
        let mut ranked: Vec<&Rule> = self.rules.values().collect();
        ranked.sort_by(|a, b| {
            (a.origin, std::cmp::Reverse(a.priority), &a.id).cmp(&(
                b.origin,
                std::cmp::Reverse(b.priority),
                &b.id,
            ))
        });
        let mut reports: BTreeMap<String, RuleReport> = BTreeMap::new();
        let mut signals = signals.clone();
        let mut fired: BTreeSet<String> = BTreeSet::new();
        let mut intents: Vec<Intent> = Vec::new();
        let mut claimed: BTreeMap<String, String> = BTreeMap::new();
        let mut evaluations = 0usize;
        let mut passes = 0usize;
        let mut exhausted = false;
        let mut overriding: Option<Override> = None;
        let safety = constraints
            .hard_safety
            .iter()
            .next()
            .copied()
            .map(Override::HardSafety);
        let suppress = safety
            .clone()
            .or(constraints.user_pause.then_some(Override::UserPause));

        'passes: while passes < self.limits.max_passes {
            passes += 1;
            let mut new_signals: Vec<(SignalKind, SignalValue)> = Vec::new();
            for rule in &ranked {
                if fired.contains(&rule.id) {
                    continue;
                }
                if !rule.enabled {
                    reports
                        .entry(rule.id.clone())
                        .or_insert_with(|| report(rule, Vec::new(), RuleStatus::Disabled));
                    continue;
                }
                let mut outcomes = Vec::new();
                let mut verdict = Tri::True;
                for condition in core::iter::once(&rule.trigger).chain(&rule.conditions) {
                    if evaluations >= self.limits.max_condition_evaluations {
                        exhausted = true;
                        break 'passes;
                    }
                    evaluations += 1;
                    let outcome = condition.evaluate(&signals);
                    outcomes.push((condition.signal, outcome));
                    verdict = match (verdict, outcome) {
                        (Tri::False, _) | (_, Tri::False) => Tri::False,
                        (Tri::Unknown, _) | (_, Tri::Unknown) => Tri::Unknown,
                        _ => Tri::True,
                    };
                }
                let status = match verdict {
                    Tri::Unknown => RuleStatus::Unknown,
                    Tri::False => RuleStatus::NotMatched,
                    Tri::True => {
                        let cooling = self
                            .last_fired_ms
                            .get(&rule.id)
                            .is_some_and(|last| now_ms.saturating_sub(*last) < rule.cooldown_ms);
                        let slot = rule.action.slot();
                        let manual = match &rule.action {
                            Action::SetParameter { key, .. }
                                if constraints.manual_locks.contains(key) =>
                            {
                                Some(Override::ManualLock(key.clone()))
                            }
                            _ => None,
                        };
                        if cooling {
                            RuleStatus::CoolingDown
                        } else if let Some(why) = suppress.clone().or(manual) {
                            overriding.get_or_insert_with(|| why.clone());
                            RuleStatus::Overridden(why)
                        } else if let Some(winner) = claimed.get(&slot) {
                            RuleStatus::Overridden(Override::HigherRule(winner.clone()))
                        } else if self.applied.get(&slot) == Some(&rule.action) {
                            RuleStatus::Redundant
                        } else if intents.len() >= self.limits.max_actions {
                            exhausted = true;
                            RuleStatus::Overridden(Override::BudgetExhausted)
                        } else {
                            claimed.insert(slot.clone(), rule.id.clone());
                            intents.push(Intent {
                                rule_id: rule.id.clone(),
                                origin: rule.origin,
                                action: rule.action.clone(),
                            });
                            self.last_fired_ms.insert(rule.id.clone(), now_ms);
                            self.applied.insert(slot, rule.action.clone());
                            fired.insert(rule.id.clone());
                            new_signals.extend(feedback(&rule.action));
                            RuleStatus::Chosen
                        }
                    }
                };
                reports.insert(rule.id.clone(), report(rule, outcomes, status));
            }
            if new_signals.is_empty() {
                break;
            }
            let mut changed = false;
            for (kind, value) in new_signals {
                if signals.get(kind) != Some(&value) {
                    changed = true;
                }
                signals.values.insert(kind, Some(value));
            }
            if !changed {
                break;
            }
            if passes == self.limits.max_passes {
                exhausted = true;
            }
        }

        let mut rule_reports = Vec::with_capacity(ranked.len());
        for rule in &ranked {
            if let Some(r) = reports.remove(&rule.id) {
                rule_reports.push(r);
            }
        }
        let snapshot = EvaluationSnapshot {
            step: self.step,
            at_ms: now_ms,
            rules: rule_reports,
            chosen: intents.first().cloned(),
            overriding: if intents.is_empty() {
                overriding.or(safety)
            } else {
                None
            },
            passes,
            budget_exhausted: exhausted,
        };
        self.last = snapshot.clone();
        Evaluation { intents, snapshot }
    }
}

fn serialize_reason<S: serde::Serializer>(
    reason: &PauseReason,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&format!("{reason:?}"))
}

fn report(rule: &Rule, conditions: Vec<(SignalKind, Tri)>, status: RuleStatus) -> RuleReport {
    RuleReport {
        rule_id: rule.id.clone(),
        status,
        conditions,
    }
}
