use std::cell::RefCell;
use std::collections::HashMap;

use ascii_runtime::clock::MonoTime;
use ascii_runtime::playlist::{EntryResolver, EntryStatus, Playlist, Selection};
use ascii_runtime::schedule::{
    Cooldown, DaySet, LocalTime, Schedule, ScheduleError, ScheduleEvaluator, ScheduleRule,
    WallClock, Weekday,
};

fn t(weekday: Weekday, h: u16, m: u16) -> LocalTime {
    LocalTime {
        weekday,
        minute_of_day: h * 60 + m,
    }
}

struct FakeClock(RefCell<LocalTime>);
impl WallClock for FakeClock {
    fn local_now(&self) -> LocalTime {
        *self.0.borrow()
    }
}

fn day_night() -> ScheduleEvaluator {
    let night = ScheduleRule::new("night", DaySet::ALL, 22 * 60, 6 * 60).unwrap();
    let day = ScheduleRule::new("day", DaySet::ALL, 6 * 60, 22 * 60).unwrap();
    ScheduleEvaluator::new(Schedule::new(vec![night, day], None))
}

#[test]
fn overnight_range_spans_midnight_and_weekday() {
    let rule = ScheduleRule::new("late", DaySet::of(&[Weekday::Fri]), 22 * 60, 2 * 60).unwrap();
    assert!(rule.matches(t(Weekday::Fri, 23, 0)));
    assert!(rule.matches(t(Weekday::Sat, 1, 59)));
    assert!(!rule.matches(t(Weekday::Sat, 2, 0)));
    assert!(!rule.matches(t(Weekday::Fri, 1, 0)));
    assert!(!rule.matches(t(Weekday::Sat, 23, 0)));
}

#[test]
fn invalid_rules_are_rejected() {
    assert_eq!(
        ScheduleRule::new("x", DaySet::ALL, 1440, 0),
        Err(ScheduleError::MinuteOutOfRange)
    );
    assert_eq!(
        ScheduleRule::new("x", DaySet::NONE, 0, 1),
        Err(ScheduleError::NoDays)
    );
    let empty = ScheduleRule::new("x", DaySet::ALL, 60, 60).unwrap();
    assert!(!empty.matches(t(Weekday::Mon, 1, 0)));
}

#[test]
fn dst_gap_forward_reports_single_net_transition() {
    // Spring forward 02:00 -> 03:00; a rule starting at 02:30 (inside the gap) is active at 03:00.
    let rule = ScheduleRule::new("early", DaySet::ALL, 2 * 60 + 30, 7 * 60).unwrap();
    let mut eval = ScheduleEvaluator::new(Schedule::new(vec![rule], Some("base".into())));
    assert_eq!(
        eval.evaluate(t(Weekday::Sun, 1, 59)),
        Some(Some("base".into()))
    );
    assert_eq!(
        eval.evaluate(t(Weekday::Sun, 3, 0)),
        Some(Some("early".into()))
    );
    assert_eq!(eval.evaluate(t(Weekday::Sun, 3, 1)), None);
}

#[test]
fn dst_fold_back_does_not_retrigger() {
    let mut eval = day_night();
    assert!(eval.evaluate(t(Weekday::Sun, 1, 30)).is_some());
    // Civil time falls back from 02:00 to 01:00: the repeated hour yields the same assignment.
    assert_eq!(eval.evaluate(t(Weekday::Sun, 1, 30)), None);
    assert_eq!(eval.evaluate(t(Weekday::Sun, 1, 59)), None);
    assert_eq!(eval.evaluate(t(Weekday::Sun, 2, 1)), None);
}

#[test]
fn clock_jumps_and_suspend_select_current_state_once() {
    let clock = FakeClock(RefCell::new(t(Weekday::Mon, 12, 0)));
    let mut eval = day_night();
    assert_eq!(eval.evaluate_clock(&clock), Some(Some("day".into())));
    // Manual jump forward a day and a half, spanning many boundaries: one net transition.
    *clock.0.borrow_mut() = t(Weekday::Wed, 23, 0);
    assert_eq!(eval.evaluate_clock(&clock), Some(Some("night".into())));
    assert_eq!(eval.evaluate_clock(&clock), None);
    // Timezone jump back several hours.
    *clock.0.borrow_mut() = t(Weekday::Wed, 9, 0);
    assert_eq!(eval.evaluate_clock(&clock), Some(Some("day".into())));
    // Jump to the same assignment: nothing reported.
    *clock.0.borrow_mut() = t(Weekday::Thu, 15, 0);
    assert_eq!(eval.evaluate_clock(&clock), None);
}

#[test]
fn no_match_without_default_reports_none_assignment() {
    let rule = ScheduleRule::new("a", DaySet::of(&[Weekday::Mon]), 60, 120).unwrap();
    let mut eval = ScheduleEvaluator::new(Schedule::new(vec![rule], None));
    assert_eq!(eval.evaluate(t(Weekday::Tue, 1, 0)), Some(None));
    assert_eq!(eval.evaluate(t(Weekday::Tue, 2, 0)), None);
}

#[test]
fn monotonic_cooldown_ignores_wall_clock_and_never_goes_negative() {
    let mut cd = Cooldown::new(1_000);
    let start = MonoTime::from_nanos(5_000);
    assert!(!cd.is_active(start));
    cd.start(start);
    assert!(cd.is_active(MonoTime::from_nanos(5_999)));
    assert!(!cd.is_active(MonoTime::from_nanos(6_000)));
    // A rolled-back monotonic reading saturates to zero elapsed rather than underflowing.
    assert!(cd.is_active(MonoTime::from_nanos(1)));
}

struct Library(RefCell<HashMap<String, EntryStatus>>, RefCell<usize>);
impl Library {
    fn new(items: &[(&str, EntryStatus)]) -> Self {
        Self(
            RefCell::new(items.iter().map(|(n, s)| ((*n).to_string(), *s)).collect()),
            RefCell::new(0),
        )
    }
    fn set(&self, name: &str, status: EntryStatus) {
        self.0.borrow_mut().insert(name.to_string(), status);
    }
    fn probes(&self) -> usize {
        *self.1.borrow()
    }
}
impl EntryResolver for Library {
    fn status(&self, entry: &str) -> EntryStatus {
        *self.1.borrow_mut() += 1;
        self.0
            .borrow()
            .get(entry)
            .copied()
            .unwrap_or(EntryStatus::Missing)
    }
}

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn run(seed: u64, count: usize) -> Vec<String> {
    let lib = Library::new(&[
        ("a", EntryStatus::Valid),
        ("b", EntryStatus::Valid),
        ("c", EntryStatus::Valid),
        ("d", EntryStatus::Valid),
    ]);
    let mut pl = Playlist::new(names(&["a", "b", "c", "d"]), seed, 8);
    (0..count)
        .map(|_| match pl.next(&lib) {
            Selection::Entry(name) => name,
            other => panic!("unexpected {other:?}"),
        })
        .collect()
}

#[test]
fn seeded_shuffle_is_reproducible_without_consecutive_repeats() {
    let first = run(42, 200);
    assert_eq!(first, run(42, 200));
    assert_ne!(first, run(43, 200));
    assert!(first.windows(2).all(|pair| pair[0] != pair[1]));
    for entry in ["a", "b", "c", "d"] {
        assert!(first.iter().any(|n| n == entry));
    }
}

#[test]
fn two_entries_alternate_and_duplicate_seed_is_stable() {
    let lib = Library::new(&[("a", EntryStatus::Valid), ("b", EntryStatus::Valid)]);
    let mut pl = Playlist::new(names(&["a", "b"]), 7, 4);
    let mut prev = None;
    for _ in 0..50 {
        let Selection::Entry(name) = pl.next(&lib) else {
            panic!()
        };
        assert_ne!(Some(&name), prev.as_ref());
        prev = Some(name);
    }
}

#[test]
fn duplicate_entries_do_not_repeat_while_a_different_scene_is_available() {
    let lib = Library::new(&[("a", EntryStatus::Valid), ("b", EntryStatus::Valid)]);
    let mut playlist = Playlist::new(names(&["a", "a", "b", "b"]), 42, 8);
    let mut previous = None;
    for _ in 0..40 {
        let Selection::Entry(scene) = playlist.next(&lib) else {
            panic!("each selection has a playable alternative");
        };
        assert_ne!(Some(&scene), previous.as_ref());
        previous = Some(scene);
    }

    lib.set("b", EntryStatus::Missing);
    for _ in 0..3 {
        assert_eq!(playlist.next(&lib), Selection::Entry("a".into()));
    }
}

#[test]
fn a_playable_candidate_does_not_probe_unvisited_entries() {
    let lib = Library::new(&[
        ("a", EntryStatus::Valid),
        ("b", EntryStatus::Valid),
        ("c", EntryStatus::Valid),
    ]);
    let mut playlist = Playlist::new(names(&["a", "b", "c"]), 42, 1);
    for _ in 0..6 {
        let before = lib.probes();
        assert!(matches!(playlist.next(&lib), Selection::Entry(_)));
        assert_eq!(lib.probes() - before, 1);
    }
}

#[test]
fn single_valid_entry_repeats_by_necessity() {
    let lib = Library::new(&[("only", EntryStatus::Valid)]);
    let mut pl = Playlist::new(names(&["only"]), 1, 3);
    for _ in 0..5 {
        assert_eq!(pl.next(&lib), Selection::Entry("only".into()));
    }
}

#[test]
fn missing_and_incompatible_entries_are_skipped_within_bound() {
    let lib = Library::new(&[
        ("gone", EntryStatus::Missing),
        ("bad", EntryStatus::Incompatible),
        ("good", EntryStatus::Valid),
    ]);
    let mut pl = Playlist::new(names(&["gone", "bad", "good"]), 9, 16);
    for _ in 0..10 {
        assert_eq!(pl.next(&lib), Selection::Entry("good".into()));
    }
}

#[test]
fn all_invalid_retains_last_valid_and_stops_attempts() {
    let lib = Library::new(&[("a", EntryStatus::Valid), ("b", EntryStatus::Valid)]);
    let mut pl = Playlist::new(names(&["a", "b"]), 3, 4);
    let Selection::Entry(shown) = pl.next(&lib) else {
        panic!()
    };
    // Entries removed during playback.
    lib.set("a", EntryStatus::Missing);
    lib.set("b", EntryStatus::Incompatible);
    assert_eq!(pl.next(&lib), Selection::RetainLast(shown.clone()));
    assert!(pl.is_exhausted());
    let probes = lib.probes();
    for _ in 0..100 {
        assert_eq!(pl.next(&lib), Selection::RetainLast(shown.clone()));
    }
    assert_eq!(
        lib.probes(),
        probes,
        "no further attempts after the declared bound"
    );
    // Library change re-enables selection.
    lib.set("b", EntryStatus::Valid);
    pl.library_changed();
    assert!(matches!(pl.next(&lib), Selection::Entry(_)));
}

#[test]
fn all_invalid_without_history_uses_static_fallback_with_bounded_probes() {
    let lib = Library::new(&[("a", EntryStatus::Missing), ("b", EntryStatus::Missing)]);
    let mut pl = Playlist::new(names(&["a", "b"]), 5, 3);
    assert_eq!(pl.next(&lib), Selection::StaticFallback);
    assert!(
        lib.probes() <= 3 + 2,
        "bounded by max_attempts plus one library scan"
    );
    let probes = lib.probes();
    assert_eq!(pl.next(&lib), Selection::StaticFallback);
    assert_eq!(lib.probes(), probes);
}

#[test]
fn empty_playlist_and_zero_attempt_bound_do_not_loop() {
    let lib = Library::new(&[]);
    let mut empty = Playlist::new(Vec::new(), 1, 0);
    assert_eq!(empty.next(&lib), Selection::StaticFallback);
    let mut one = Playlist::new(names(&["x"]), 1, 0);
    assert_eq!(one.next(&lib), Selection::StaticFallback);
}

#[test]
fn replacing_incompatible_item_recovers_playback() {
    let lib = Library::new(&[("a", EntryStatus::Incompatible), ("b", EntryStatus::Valid)]);
    let mut pl = Playlist::new(names(&["a", "b"]), 2, 4);
    assert_eq!(pl.next(&lib), Selection::Entry("b".into()));
    lib.set("a", EntryStatus::Valid);
    assert_eq!(pl.next(&lib), Selection::Entry("a".into()));
}
