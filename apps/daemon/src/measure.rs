// APP-001 measurement driver (budgets E7, E8 resume and E9 of docs/ui/app-design.md).
//
// The steady states of `--measure-state` are fixed at launch. Two states change while they run:
// `resuming` hides and shows the wallpaper through the hidden-display gate, and `switching`
// requests the next built-in scene through the same queue as the tray and the CLI. This type only
// decides when the next step is due and records what the harness reads; the run loop carries the
// steps out with its production code. It exists only in a cloaked measurement run.

use std::time::{Duration, Instant};

use super::startup::MeasureState;

/// Time between steps without `--measure-cycle-ms`.
const DEFAULT_RESUME_CYCLE: Duration = Duration::from_secs(2);
const DEFAULT_SWITCH_CYCLE: Duration = Duration::from_secs(5);
/// Hidden time before the idle trim in the `resuming` state, instead of 30 s: every measured
/// resume then starts from a trimmed working set, the slowest case a person can meet.
pub(crate) const RESUMING_TRIM_AFTER: Duration = Duration::from_secs(1);

/// What the loop must do now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MeasureStep {
    Hide,
    Show,
    SwitchScene,
}

#[derive(Clone, Debug)]
pub(crate) struct MeasureDriver {
    state: MeasureState,
    cycle: Duration,
    next: Option<Instant>,
    hidden: bool,
    /// When the wallpaper became visible again; set until the next frame is presented.
    shown_at: Option<Instant>,
    resumes: u64,
    slowest_resume: Duration,
    switches: u64,
    last_switch: Option<Instant>,
}

impl MeasureDriver {
    pub(crate) fn new(state: MeasureState, cycle: Option<Duration>) -> Self {
        Self {
            state,
            cycle: cycle.unwrap_or(if state == MeasureState::Switching {
                DEFAULT_SWITCH_CYCLE
            } else {
                DEFAULT_RESUME_CYCLE
            }),
            next: None,
            hidden: false,
            shown_at: None,
            resumes: 0,
            slowest_resume: Duration::ZERO,
            switches: 0,
            last_switch: None,
        }
    }

    /// The step due at `now`, if any. Steps start one cycle after the first presented frame.
    pub(crate) fn step(
        &mut self,
        now: Instant,
        first_frame_presented: bool,
    ) -> Option<MeasureStep> {
        if !matches!(self.state, MeasureState::Resuming | MeasureState::Switching)
            || !first_frame_presented
        {
            return None;
        }
        let due = *self.next.get_or_insert(now + self.cycle);
        if now < due {
            return None;
        }
        self.next = Some(now + self.cycle);
        if self.state == MeasureState::Switching {
            return Some(MeasureStep::SwitchScene);
        }
        self.hidden = !self.hidden;
        if self.hidden {
            // A resume that never presented counts with the whole time it was given.
            self.finish_resume(now);
            Some(MeasureStep::Hide)
        } else {
            // From when the change was due, so a late wakeup counts against the budget.
            self.shown_at = Some(due);
            Some(MeasureStep::Show)
        }
    }

    /// A frame reached the surface.
    pub(crate) fn presented(&mut self, now: Instant) {
        if !self.hidden {
            self.finish_resume(now);
        }
    }

    /// The loop applied a scene.
    pub(crate) fn switched(&mut self, now: Instant) {
        self.switches += 1;
        self.last_switch = Some(now);
    }

    /// When the loop must wake for the next step.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.next
    }

    pub(crate) fn resumes(&self) -> u64 {
        self.resumes
    }

    pub(crate) fn slowest_resume(&self) -> Duration {
        self.slowest_resume
    }

    pub(crate) fn switches(&self) -> u64 {
        self.switches
    }

    pub(crate) fn last_switch(&self) -> Option<Instant> {
        self.last_switch
    }

    fn finish_resume(&mut self, now: Instant) {
        if let Some(shown) = self.shown_at.take() {
            self.resumes += 1;
            self.slowest_resume = self
                .slowest_resume
                .max(now.saturating_duration_since(shown));
        }
    }
}

#[cfg(test)]
mod measure_tests {
    use super::*;

    #[test]
    fn steady_states_never_step() {
        let now = Instant::now();
        for state in [
            MeasureState::Animating,
            MeasureState::Paused,
            MeasureState::Covered,
            MeasureState::Battery,
            MeasureState::Static,
        ] {
            let mut driver = MeasureDriver::new(state, Some(Duration::ZERO));
            assert_eq!(driver.step(now, true), None);
            assert_eq!(driver.deadline(), None);
        }
    }

    #[test]
    fn resuming_times_each_show_from_when_it_was_due_to_the_next_frame() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut driver =
            MeasureDriver::new(MeasureState::Resuming, Some(Duration::from_millis(1000)));
        assert_eq!(driver.step(at(0), false), None);
        assert_eq!(
            driver.deadline(),
            None,
            "nothing starts before the first frame"
        );
        assert_eq!(driver.step(at(0), true), None);
        assert_eq!(driver.deadline(), Some(at(1000)));
        driver.presented(at(500));
        assert_eq!(driver.resumes(), 0, "a frame without a resume is not one");
        assert_eq!(driver.step(at(1000), true), Some(MeasureStep::Hide));
        // The loop wakes 30 ms late and presents 20 ms after that: 50 ms.
        assert_eq!(driver.step(at(2030), true), Some(MeasureStep::Show));
        driver.presented(at(2050));
        driver.presented(at(2090));
        assert_eq!(driver.resumes(), 1);
        assert_eq!(driver.slowest_resume(), Duration::from_millis(50));
        // A resume that presents nothing before the next hide is counted, not lost.
        assert_eq!(driver.step(at(3030), true), Some(MeasureStep::Hide));
        assert_eq!(driver.step(at(4030), true), Some(MeasureStep::Show));
        assert_eq!(driver.step(at(5030), true), Some(MeasureStep::Hide));
        assert_eq!(driver.resumes(), 2);
        assert_eq!(driver.slowest_resume(), Duration::from_millis(1000));
    }

    #[test]
    fn switching_asks_for_a_scene_every_cycle_and_counts_applied_ones() {
        let start = Instant::now();
        let mut driver = MeasureDriver::new(MeasureState::Switching, None);
        assert_eq!(driver.step(start, true), None);
        let due = start + DEFAULT_SWITCH_CYCLE;
        assert_eq!(driver.step(due, true), Some(MeasureStep::SwitchScene));
        assert_eq!(driver.switches(), 0);
        driver.switched(due);
        assert_eq!((driver.switches(), driver.last_switch()), (1, Some(due)));
        assert_eq!(driver.step(due, true), None);
    }
}
