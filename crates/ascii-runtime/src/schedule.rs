//! Wall-clock schedules with explicit clock-change semantics.
//!
//! # Time model
//!
//! * Schedules are evaluated against **local civil time** ([`LocalTime`]: weekday plus minute of
//!   day) supplied by a [`WallClock`]. The host adapter owns the timezone database; this crate
//!   never reads the OS clock, so tests use fake clocks and record no tz-database assumption
//!   beyond "the clock reports the civil time the user sees".
//! * Durations, cooldowns and simulation use [`MonoTime`] only. Wall-clock changes never
//!   affect them, and a monotonic reading that goes backwards saturates to a zero duration
//!   instead of producing a negative one.
//!
//! # Ambiguity policy
//!
//! A schedule rule is a half-open civil interval `[start, end)` on selected weekdays. The current
//! assignment is a pure function of the civil time, so:
//!
//! * **DST gap** (a civil time that does not exist, e.g. 02:30): the clock skips it. A rule that
//!   starts inside the gap is already active at the first civil time after the gap.
//! * **DST fold** (a civil time that occurs twice): both occurrences yield the same assignment and
//!   the second pass produces no new transition.
//! * **Overnight rules** (`start > end`, e.g. 22:00-06:00): active from `start` on a selected
//!   weekday until `end` on the following day. A rule with `start == end` is empty.
//! * **Timezone or manual clock jumps** (forward or back, any size): the next evaluation selects
//!   the assignment for the new civil time. Missed triggers are never replayed; at most one
//!   transition (the net change) is reported per evaluation, including after long suspend.
//!
//! When several rules match, the first declared rule wins; if none match, the default applies.

use core::fmt;

use crate::clock::MonoTime;

/// Minutes in a civil day.
pub const MINUTES_PER_DAY: u16 = 24 * 60;

/// Day of week, Monday first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Weekday {
    /// Monday.
    Mon,
    /// Tuesday.
    Tue,
    /// Wednesday.
    Wed,
    /// Thursday.
    Thu,
    /// Friday.
    Fri,
    /// Saturday.
    Sat,
    /// Sunday.
    Sun,
}

impl Weekday {
    const fn index(self) -> u8 {
        self as u8
    }

    /// Returns the following weekday.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Mon => Self::Tue,
            Self::Tue => Self::Wed,
            Self::Wed => Self::Thu,
            Self::Thu => Self::Fri,
            Self::Fri => Self::Sat,
            Self::Sat => Self::Sun,
            Self::Sun => Self::Mon,
        }
    }

    /// Returns the preceding weekday.
    #[must_use]
    pub const fn previous(self) -> Self {
        match self {
            Self::Mon => Self::Sun,
            Self::Tue => Self::Mon,
            Self::Wed => Self::Tue,
            Self::Thu => Self::Wed,
            Self::Fri => Self::Thu,
            Self::Sat => Self::Fri,
            Self::Sun => Self::Sat,
        }
    }
}

/// A set of weekdays.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DaySet(u8);

impl DaySet {
    /// Every day.
    pub const ALL: Self = Self(0b111_1111);
    /// No day.
    pub const NONE: Self = Self(0);

    /// Builds a set from the given days.
    #[must_use]
    pub fn of(days: &[Weekday]) -> Self {
        Self(days.iter().fold(0, |bits, day| bits | (1 << day.index())))
    }

    /// Returns whether `day` is in the set.
    #[must_use]
    pub const fn contains(self, day: Weekday) -> bool {
        self.0 & (1 << day.index()) != 0
    }
}

/// Local civil time as the user sees it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalTime {
    /// Civil weekday.
    pub weekday: Weekday,
    /// Civil minute of day, `0..1440`.
    pub minute_of_day: u16,
}

/// Source of local civil time. The host adapter implements it with the OS timezone database.
pub trait WallClock {
    /// Returns the current local civil time.
    fn local_now(&self) -> LocalTime;
}

/// A cooldown measured only on monotonic time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cooldown {
    duration_nanos: u64,
    started: Option<MonoTime>,
}

impl Cooldown {
    /// Creates an idle cooldown of `duration_nanos`.
    #[must_use]
    pub const fn new(duration_nanos: u64) -> Self {
        Self {
            duration_nanos,
            started: None,
        }
    }

    /// Starts (or restarts) the cooldown at `now`.
    pub fn start(&mut self, now: MonoTime) {
        self.started = Some(now);
    }

    /// Returns whether the cooldown is still running at `now`.
    #[must_use]
    pub fn is_active(&self, now: MonoTime) -> bool {
        // A reading earlier than the start saturates to zero elapsed time, never negative.
        self.started.is_some_and(|start| {
            now.as_nanos().saturating_sub(start.as_nanos()) < self.duration_nanos
        })
    }
}

/// Validation failures for schedule rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScheduleError {
    /// A start or end minute is not below 1440.
    MinuteOutOfRange,
    /// The rule has no selected weekday.
    NoDays,
}

impl fmt::Display for ScheduleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MinuteOutOfRange => formatter.write_str("minute of day must be below 1440"),
            Self::NoDays => formatter.write_str("rule selects no weekday"),
        }
    }
}

impl std::error::Error for ScheduleError {}

/// One schedule rule assigning `target` during a civil interval.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleRule {
    target: String,
    days: DaySet,
    start: u16,
    end: u16,
}

impl ScheduleRule {
    /// Creates a rule active from `start` to `end` (exclusive); `start > end` is overnight.
    ///
    /// # Errors
    ///
    /// Returns [`ScheduleError`] for out-of-range minutes or an empty day set.
    pub fn new(
        target: impl Into<String>,
        days: DaySet,
        start: u16,
        end: u16,
    ) -> Result<Self, ScheduleError> {
        if start >= MINUTES_PER_DAY || end >= MINUTES_PER_DAY {
            return Err(ScheduleError::MinuteOutOfRange);
        }
        if days == DaySet::NONE {
            return Err(ScheduleError::NoDays);
        }
        Ok(Self {
            target: target.into(),
            days,
            start,
            end,
        })
    }

    /// Returns whether the rule is active at `time`.
    #[must_use]
    pub fn matches(&self, time: LocalTime) -> bool {
        let minute = time.minute_of_day;
        if self.start < self.end {
            self.days.contains(time.weekday) && minute >= self.start && minute < self.end
        } else if self.start > self.end {
            // Overnight: the tail after midnight belongs to the previous weekday's rule.
            (self.days.contains(time.weekday) && minute >= self.start)
                || (self.days.contains(time.weekday.previous()) && minute < self.end)
        } else {
            false
        }
    }
}

/// A set of rules plus a default assignment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Schedule {
    rules: Vec<ScheduleRule>,
    default_target: Option<String>,
}

impl Schedule {
    /// Creates a schedule; first matching rule wins, else `default_target`.
    #[must_use]
    pub fn new(rules: Vec<ScheduleRule>, default_target: Option<String>) -> Self {
        Self {
            rules,
            default_target,
        }
    }

    /// Returns the intended assignment at `time`.
    #[must_use]
    pub fn assignment_at(&self, time: LocalTime) -> Option<&str> {
        self.rules
            .iter()
            .find(|rule| rule.matches(time))
            .map(|rule| rule.target.as_str())
            .or(self.default_target.as_deref())
    }
}

/// Tracks the applied assignment and reports at most one net transition per evaluation.
#[derive(Clone, Debug)]
pub struct ScheduleEvaluator {
    schedule: Schedule,
    applied: Option<Option<String>>,
}

impl ScheduleEvaluator {
    /// Creates an evaluator that has not applied anything yet.
    #[must_use]
    pub fn new(schedule: Schedule) -> Self {
        Self {
            schedule,
            applied: None,
        }
    }

    /// Evaluates the current civil time. Returns `Some(target)` (inner `None` means "no
    /// assignment") only when the intended state differs from the last one applied; every
    /// intermediate state skipped by a clock jump or suspend is ignored.
    pub fn evaluate(&mut self, time: LocalTime) -> Option<Option<String>> {
        let intended = self.schedule.assignment_at(time).map(str::to_owned);
        if self.applied.as_ref() == Some(&intended) {
            return None;
        }
        self.applied = Some(intended.clone());
        Some(intended)
    }

    /// Evaluates using a [`WallClock`].
    pub fn evaluate_clock(&mut self, clock: &dyn WallClock) -> Option<Option<String>> {
        self.evaluate(clock.local_now())
    }
}
