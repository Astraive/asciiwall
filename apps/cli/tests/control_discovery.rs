//! SEC-001 / QA-001: the CLI discovers the running controller through the `ascii-ipc` discovery
//! authority, and a real console Ctrl+C reaches the controller as an authenticated `job.cancel`.
//!
//! `cargo test -p asciiwall-cli --test control_discovery`

#[cfg(windows)]
mod windows {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use ascii_core::CancellationToken;
    use ascii_ipc::commands::{
        CommandState, ControllerCommands, NoStaging, PauseReason, Permissions, Request,
    };
    use ascii_ipc::{
        AuthorizedScope, ControllerService, Envelope, Error, Handler, JobContext, Operation,
        Outcome, PeerIdentity, Rejection, TrustedController,
    };
    use asciiwall_cli::control::{
        ControlCommand, ControlOptions, DESKTOP_APPLICATION, DESKTOP_IMAGE, DiscoveryLocator,
        Target, run,
    };
    use serde_json::{Value, json};
    use windows_sys::Win32::System::Console::{
        AttachConsole, CTRL_C_EVENT, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    const ROLE: &str = "ASCIIWALL_CLI_DISCOVERY_ROLE";
    const MARKER: &str = "ASCIIWALL_CLI_DISCOVERY_MARKER";
    const TARGET_PID: &str = "ASCIIWALL_CLI_DISCOVERY_PID";
    /// Exit code of the controller fixture when another desktop controller already runs.
    const OCCUPIED: i32 = 3;
    static NEXT: AtomicU32 = AtomicU32::new(0);

    fn namespace() -> String {
        format!(
            "cli-disc-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn seeded_state() -> CommandState {
        let mut state = CommandState::new(vec!["d1".into(), "d2".into()]).unwrap();
        let envelope = Envelope {
            protocol_version: ascii_ipc::PROTOCOL_VERSION,
            session_id: String::new(),
            request_id: "seed".into(),
            generation: 0,
            operation: String::new(),
            expected_revision: Some(state.revision()),
            payload: Value::Null,
        };
        let seeded = state.commit(
            &Request::Import {
                package_id: "pkg".into(),
                units: 1,
            },
            &envelope,
            || Ok(()),
        );
        assert!(matches!(seeded, Outcome::Succeeded { .. }));
        state
    }

    fn commands() -> Arc<ControllerCommands> {
        Arc::new(ControllerCommands::new(
            seeded_state(),
            Permissions::ALL,
            NoStaging,
        ))
    }

    fn execute(locator: &DiscoveryLocator, command: ControlCommand) -> Result<Value, (u8, String)> {
        run(
            &command,
            &ControlOptions::default(),
            locator,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .map(|report| report.json)
        .map_err(|error| (error.exit, error.code.to_string()))
    }

    fn this_image() -> TrustedController {
        TrustedController::new(std::env::current_exe().unwrap()).unwrap()
    }

    #[test]
    fn the_cli_discovers_and_drives_the_running_controller() {
        let application = namespace();
        let handler = commands();
        let _service = ControllerService::start(&application, Arc::clone(&handler)).unwrap();
        let locator = DiscoveryLocator::new(&application, this_image());
        let displays = execute(&locator, ControlCommand::DisplaysList).unwrap();
        assert_eq!(displays["displays"], json!(["d1", "d2"]), "{displays}");
        execute(
            &locator,
            ControlCommand::Apply {
                package: "pkg".into(),
                target: Target::AllDisplays,
            },
        )
        .unwrap();
        execute(
            &locator,
            ControlCommand::Pause {
                target: Target::Display("d1".into()),
            },
        )
        .unwrap();
        // A controller-owned reason (the desktop publishes session lock and power) survives a
        // CLI resume, which clears only the user reason.
        assert!(
            handler
                .state()
                .unwrap()
                .set_system_pause("d1", PauseReason::SessionLocked, true)
        );
        execute(
            &locator,
            ControlCommand::Resume {
                target: Target::Display("d1".into()),
            },
        )
        .unwrap();
        let status = execute(&locator, ControlCommand::Status { job: None }).unwrap();
        let text = status.to_string();
        assert!(text.contains("session_locked"), "{text}");
        execute(
            &locator,
            ControlCommand::Stop {
                target: Target::Display("d2".into()),
            },
        )
        .unwrap();
        execute(&locator, ControlCommand::Quit).unwrap();
        let state = handler.state().unwrap();
        assert!(state.quit_requested());
        assert!(state.assignment("d2").is_none(), "stop removed d2");
        assert!(state.assignment("d1").is_some());
    }

    #[test]
    fn doctor_reports_the_live_host_state_from_the_running_controller() {
        use ascii_ipc::commands::{HostComponent, HostDisplay, HostReport};
        let application = namespace();
        let handler = commands();
        {
            let mut state = handler.state().unwrap();
            state.set_host_report(HostReport {
                adapter: "windows-desktop-host",
                support_tier: "supported",
                health: "degraded",
                displays: vec![HostDisplay {
                    display_id: "d1".into(),
                    left_px: 0,
                    top_px: 0,
                    width_px: 2560,
                    height_px: 1440,
                    surface: "attached",
                }],
                workers: vec![HostComponent {
                    name: "presenter",
                    state: "running",
                }],
                permissions: vec![HostComponent {
                    name: "pointer_observation",
                    state: "denied",
                }],
            });
        }
        let _service = ControllerService::start(&application, Arc::clone(&handler)).unwrap();
        let locator = DiscoveryLocator::new(&application, this_image());
        let apply = ControlCommand::Apply {
            package: "pkg".into(),
            target: Target::AllDisplays,
        };
        execute(&locator, apply).unwrap();
        let pause = ControlCommand::Pause {
            target: Target::Display("d2".into()),
        };
        execute(&locator, pause).unwrap();
        let status = asciiwall_cli::control::live_status(&locator).expect("live status");
        let live = asciiwall_cli::doctor::LiveHost {
            status: Some(status),
            recent_events: vec!["t=1 id=host.started rev=1".into()],
        };
        let report = asciiwall_cli::doctor::report_with(
            &asciiwall_cli::doctor::DoctorArgs::default(),
            &live,
        )
        .unwrap();
        let json = &report.json;
        assert_eq!(json["live_host"], true, "{json}");
        let text = json["report"].to_string();
        for expected in [
            "windows-desktop-host",
            "degraded",
            "presenter",
            "pointer_observation",
            "user-pause",
            "2560",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
        assert_eq!(json["recent_events"][0], "t=1 id=host.started rev=1");
        assert!(report.human.contains("recent desktop events"));

        // No controller: doctor still reports, from the build alone.
        let absent = DiscoveryLocator::new(&namespace(), this_image());
        assert!(asciiwall_cli::control::live_status(&absent).is_none());
    }

    #[test]
    fn an_untrusted_or_absent_controller_is_exit_9_without_a_request() {
        let application = namespace();
        assert_eq!(
            execute(
                &DiscoveryLocator::new(&application, this_image()),
                ControlCommand::DisplaysList
            ),
            Err((9, "control.controller-unavailable".into()))
        );
        let handler = commands();
        let _service = ControllerService::start(&application, Arc::clone(&handler)).unwrap();
        let system = std::env::var_os("SystemRoot").unwrap();
        let cmd = TrustedController::new(Path::new(&system).join(r"System32\cmd.exe")).unwrap();
        assert_eq!(
            execute(
                &DiscoveryLocator::new(&application, cmd),
                ControlCommand::Quit
            ),
            Err((9, "control.unauthorized-peer".into()))
        );
        assert!(
            !handler.state().unwrap().quit_requested(),
            "nothing was sent"
        );
    }

    // -----------------------------------------------------------------------------------------
    // Process level: the shipped `asciiwall` binary, a controller next to it, and a console Ctrl+C.
    // -----------------------------------------------------------------------------------------

    /// Wraps the real command handler; `wallpaper.apply` stages until it is cancelled.
    struct SlowApply {
        inner: Arc<ControllerCommands>,
        marker: PathBuf,
    }

    impl Handler for SlowApply {
        fn authorize(
            &self,
            peer: &PeerIdentity,
            operation: Operation,
            payload: &Value,
        ) -> Result<(), Rejection> {
            self.inner.authorize(peer, operation, payload)
        }

        fn resolve_scope(
            &self,
            operation: Operation,
            payload: &Value,
        ) -> Result<AuthorizedScope, Rejection> {
            self.inner.resolve_scope(operation, payload)
        }

        fn execute(&self, operation: Operation, envelope: &Envelope, job: &JobContext) -> Outcome {
            if operation != Operation::WallpaperApply {
                return self.inner.execute(operation, envelope, job);
            }
            std::fs::write(&self.marker, b"staging").unwrap();
            let deadline = Instant::now() + Duration::from_secs(60);
            while Instant::now() < deadline {
                if let Err(reason) = job.checkpoint() {
                    return Outcome::Failed { reason };
                }
                thread::sleep(Duration::from_millis(10));
            }
            self.inner.execute(operation, envelope, job)
        }
    }

    fn fixture(image: &Path, role: &str) -> Command {
        let mut command = Command::new(image);
        command
            .args([
                "--ignored",
                "--exact",
                "windows::discovery_role_fixture",
                "--nocapture",
            ])
            .env(ROLE, role)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn wait_for(limit: Duration, mut ready: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if ready() {
                return true;
            }
            thread::sleep(Duration::from_millis(25));
        }
        false
    }

    #[test]
    fn console_ctrl_c_in_the_shipped_cli_cancels_the_controller_job() {
        let directory = tempfile::tempdir().unwrap();
        let cli = directory.path().join("asciiwall.exe");
        let controller = directory.path().join(DESKTOP_IMAGE);
        std::fs::copy(env!("CARGO_BIN_EXE_asciiwall"), &cli).unwrap();
        std::fs::copy(std::env::current_exe().unwrap(), &controller).unwrap();
        let marker = directory.path().join("apply-started");

        let mut server = fixture(&controller, "controller")
            .env(MARKER, &marker)
            .spawn()
            .unwrap();
        let trusted = TrustedController::new(&controller).unwrap();
        let observer = DiscoveryLocator::new(DESKTOP_APPLICATION, trusted.clone());
        let discovered = wait_for(Duration::from_secs(20), || {
            if server.try_wait().unwrap().is_some() {
                return true;
            }
            ascii_ipc::ControllerRendezvous::discover(DESKTOP_APPLICATION, &trusted).is_ok()
        });
        if let Some(status) = server.try_wait().unwrap() {
            if status.code() == Some(OCCUPIED) {
                eprintln!("skipped: a desktop controller already runs for this user");
                return;
            }
            panic!("controller fixture exited early: {status:?}");
        }
        assert!(discovered, "controller fixture never became discoverable");
        let before = execute(&observer, ControlCommand::Status { job: None }).unwrap();

        // Children inherit whether Ctrl+C is ignored. A user's interactive shell processes it;
        // a test runner may have disabled it, so restore the default before launching the CLI.
        // SAFETY: A null handler with FALSE only clears this process's ignore-Ctrl+C attribute.
        assert_ne!(unsafe { SetConsoleCtrlHandler(None, 0) }, 0);
        let client = Command::new(&cli)
            .args(["--json", "wallpaper", "apply", "pkg", "--display", "d1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(
            wait_for(Duration::from_secs(20), || marker.exists()),
            "the CLI's apply job never started on the controller"
        );
        let started = Instant::now();
        let sender = fixture(&std::env::current_exe().unwrap(), "ctrl-c")
            .env(TARGET_PID, client.id().to_string())
            .status()
            .unwrap();
        assert!(sender.success(), "Ctrl+C sender failed: {sender:?}");
        let output = client.wait_with_output().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "bounded cancellation"
        );
        assert_eq!(output.status.code(), Some(10), "Ctrl+C exits as cancelled");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["status"], "error", "{report}");
        assert_eq!(report["error"]["code"], "cli.cancelled", "{report}");

        // The controller committed nothing: same revision, no assignment on d1.
        let after = execute(&observer, ControlCommand::Status { job: None }).unwrap();
        assert_eq!(after["revision"], before["revision"], "{after}");
        assert!(!after.to_string().contains("\"d1\""), "{after}");
        execute(&observer, ControlCommand::Quit).unwrap();
        assert!(wait_for(Duration::from_secs(20), || server
            .try_wait()
            .unwrap()
            .is_some()));
    }

    #[test]
    #[ignore = "private process fixture for the discovery Ctrl+C test"]
    fn discovery_role_fixture() {
        match std::env::var(ROLE).as_deref() {
            Ok("controller") => {
                let marker = PathBuf::from(std::env::var_os(MARKER).unwrap());
                let inner = commands();
                let handler = Arc::new(SlowApply {
                    inner: Arc::clone(&inner),
                    marker,
                });
                let service = match ControllerService::start(DESKTOP_APPLICATION, handler) {
                    Ok(service) => service,
                    Err(Error::ControllerOccupied) => std::process::exit(OCCUPIED),
                    Err(error) => panic!("{error}"),
                };
                assert!(service.discovery_error().is_none());
                let deadline = Instant::now() + Duration::from_secs(90);
                while Instant::now() < deadline {
                    if inner.state().is_some_and(|state| state.quit_requested()) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                panic!("controller fixture was not asked to quit");
            }
            Ok("ctrl-c") => {
                let pid: u32 = std::env::var(TARGET_PID).unwrap().parse().unwrap();
                // SAFETY: Detach from this fixture's own console, join the CLI's hidden console,
                // ignore the event here, and deliver CTRL_C_EVENT to that console's processes.
                unsafe {
                    FreeConsole();
                    assert_ne!(AttachConsole(pid), 0, "{}", std::io::Error::last_os_error());
                    assert_ne!(SetConsoleCtrlHandler(None, 1), 0);
                    assert_ne!(
                        GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0),
                        0,
                        "{}",
                        std::io::Error::last_os_error()
                    );
                }
                thread::sleep(Duration::from_millis(200));
                std::process::exit(0);
            }
            role => panic!("unknown fixture role {role:?}"),
        }
    }
}
