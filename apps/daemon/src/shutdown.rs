// Desktop shutdown adapter (COR-006).
//
// `asciiwall-daemon` owns its native surfaces, hidden message window, and pointer observer on the UI
// thread that created them. This adapter drives `ascii_runtime::shutdown::ShutdownSequence` with
// that thread as the native owner: it cancels the assignment scope whose token the renderer and
// `WindowsHost` share, revokes the pointer observer, detaches every surface on the owner thread,
// and checks that no surface lease survives. The desktop process has no saved state, worker
// processes, or IPC channel, so those phases complete immediately. Logout (`WM_ENDSESSION`) uses
// the shorter logout grace periods.

use std::{error::Error, thread::ThreadId, time::Instant};

use ascii_runtime::{
    cancel::{CancelScope, Supervisor, Termination},
    clock::MonoTime,
    shutdown::{
        ShutdownHost, ShutdownMode, ShutdownParticipants, ShutdownReport, ShutdownSequence,
        SlotDrain, WaitOutcome,
    },
};

/// Desktop resources torn down by [`run_desktop_shutdown`], all owned by the UI thread.
pub(crate) trait DesktopTeardown {
    /// Refuse further control-window commands.
    fn stop_controls(&mut self);
    /// Revoke the pointer observer and clear its interaction state.
    fn revoke_observers(&mut self) -> Result<(), Box<dyn Error>>;
    /// Detach every surface and return how many surface leases remain afterwards.
    fn detach_surfaces(&mut self) -> Result<usize, Box<dyn Error>>;
}

struct DesktopShutdownHost<'a, D: DesktopTeardown> {
    teardown: &'a mut D,
    origin: Instant,
    owner: ThreadId,
    errors: Vec<Box<dyn Error>>,
}

impl<D: DesktopTeardown> DesktopShutdownHost<'_, D> {
    fn record(&mut self, result: Result<(), Box<dyn Error>>) {
        if let Err(error) = result {
            self.errors.push(error);
        }
    }
}

impl<D: DesktopTeardown> ShutdownHost for DesktopShutdownHost<'_, D> {
    fn now(&self) -> MonoTime {
        let elapsed = self.origin.elapsed().as_nanos();
        MonoTime::from_nanos(u64::try_from(elapsed).unwrap_or(u64::MAX))
    }

    fn stop_accepting_commands(&mut self) {
        self.teardown.stop_controls();
    }

    fn mark_assignments_stopping(&mut self) {}

    fn wait_for_jobs(&mut self, _deadline: MonoTime) -> WaitOutcome {
        // Rendering and conversion run synchronously on this thread and observe the cancelled
        // assignment token, so no job is in flight once the sequence reaches this phase.
        WaitOutcome::Completed
    }

    fn unsubscribe_native_observers(&mut self) {
        let result = self.teardown.revoke_observers();
        self.record(result);
    }

    fn request_native_detach(&mut self, _deadline: MonoTime) -> WaitOutcome {
        if std::thread::current().id() != self.owner {
            self.errors
                .push("desktop shutdown must detach on the native owner thread".into());
            return WaitOutcome::TimedOut;
        }
        match self.teardown.detach_surfaces() {
            Ok(0) => WaitOutcome::Completed,
            Ok(remaining) => {
                self.errors
                    .push(format!("{remaining} surface lease(s) remain after detach").into());
                WaitOutcome::TimedOut
            }
            Err(error) => {
                self.errors.push(error);
                WaitOutcome::TimedOut
            }
        }
    }

    fn drain_slots(&mut self, _deadline: MonoTime) -> SlotDrain {
        // Native presentation uses host-owned frame copies; no shared slot is in flight.
        SlotDrain::default()
    }

    fn terminate_worker(&mut self, _termination: Termination) {}

    fn persist_validated_state(&mut self, _deadline: MonoTime) -> WaitOutcome {
        WaitOutcome::Completed
    }

    fn close_ipc(&mut self) {}
}

/// Runs the bounded shutdown sequence on the calling (native owner) thread.
///
/// `root` is the application scope; its assignment child's token is shared with the renderer and
/// `WindowsHost`. Returns the first teardown error, or the report when every phase succeeded.
pub(crate) fn run_desktop_shutdown<D: DesktopTeardown>(
    mode: ShutdownMode,
    root: &CancelScope,
    teardown: &mut D,
) -> Result<ShutdownReport, Box<dyn Error>> {
    let mut host = DesktopShutdownHost {
        teardown,
        origin: Instant::now(),
        owner: std::thread::current().id(),
        errors: Vec::new(),
    };
    let mut supervisor = Supervisor::default();
    let report = ShutdownSequence::new(mode).run(
        &mut host,
        ShutdownParticipants {
            root,
            observers: None,
            supervisor: &mut supervisor,
            ledger: None,
        },
    );
    if let Some(error) = host.errors.into_iter().next() {
        return Err(error);
    }
    debug_assert_eq!(root.cancel_reason(), Some(mode.cancel_reason()));
    Ok(report)
}

/// Returns the shutdown mode for a desktop exit.
pub(crate) const fn desktop_shutdown_mode(session_ending: bool) -> ShutdownMode {
    if session_ending {
        ShutdownMode::Logout
    } else {
        ShutdownMode::Normal
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use ascii_runtime::{
        cancel::{CancelLevel, CancelReason},
        shutdown::SHUTDOWN_ORDER,
    };

    #[derive(Default)]
    struct FakeTeardown {
        log: Vec<&'static str>,
        remaining_after_detach: usize,
        observer_error: bool,
    }

    impl DesktopTeardown for FakeTeardown {
        fn stop_controls(&mut self) {
            self.log.push("stop");
        }

        fn revoke_observers(&mut self) -> Result<(), Box<dyn Error>> {
            self.log.push("revoke");
            if self.observer_error {
                Err("observer revoke failed".into())
            } else {
                Ok(())
            }
        }

        fn detach_surfaces(&mut self) -> Result<usize, Box<dyn Error>> {
            self.log.push("detach");
            Ok(self.remaining_after_detach)
        }
    }

    #[test]
    fn desktop_shutdown_cancels_render_token_before_detaching_on_owner_thread() {
        let root = CancelScope::application();
        let assignment = root.child(CancelLevel::Assignment).unwrap();
        let render_token = std::sync::Arc::clone(assignment.token());
        let mut teardown = FakeTeardown::default();
        let report = run_desktop_shutdown(ShutdownMode::Normal, &root, &mut teardown).unwrap();
        assert_eq!(teardown.log, ["stop", "revoke", "detach"]);
        assert!(render_token.is_cancelled());
        assert_eq!(assignment.cancel_reason(), Some(CancelReason::Shutdown));
        let phases: Vec<_> = report.phases.iter().map(|record| record.phase).collect();
        assert_eq!(phases, SHUTDOWN_ORDER);
        assert!(report.within_budget());
    }

    #[test]
    fn desktop_shutdown_reports_surviving_surfaces_and_observer_errors() {
        let root = CancelScope::application();
        let mut teardown = FakeTeardown {
            remaining_after_detach: 1,
            ..FakeTeardown::default()
        };
        assert!(run_desktop_shutdown(ShutdownMode::Logout, &root, &mut teardown).is_err());
        assert_eq!(root.cancel_reason(), Some(CancelReason::Logout));

        let root = CancelScope::application();
        let mut teardown = FakeTeardown {
            observer_error: true,
            ..FakeTeardown::default()
        };
        assert!(run_desktop_shutdown(ShutdownMode::Normal, &root, &mut teardown).is_err());
        assert_eq!(
            teardown.log,
            ["stop", "revoke", "detach"],
            "detach still runs"
        );
    }

    #[test]
    fn session_end_selects_logout_grace() {
        assert_eq!(desktop_shutdown_mode(true), ShutdownMode::Logout);
        assert_eq!(desktop_shutdown_mode(false), ShutdownMode::Normal);
    }

    #[test]
    fn detach_off_the_owner_thread_is_refused() {
        let mut teardown = FakeTeardown::default();
        let mut host = DesktopShutdownHost {
            teardown: &mut teardown,
            origin: Instant::now(),
            owner: std::thread::spawn(|| std::thread::current().id())
                .join()
                .unwrap(),
            errors: Vec::new(),
        };
        assert_eq!(
            host.request_native_detach(MonoTime::from_nanos(0)),
            WaitOutcome::TimedOut
        );
        assert_eq!(host.errors.len(), 1);
        assert!(teardown.log.is_empty());
    }
}
