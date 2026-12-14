//! SEC-001 production integration: trusted discovery of a separately started controller.
//!
//! `cargo test -p ascii-ipc --test discovery`

#[cfg(windows)]
mod windows {
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use ascii_ipc::commands::{CommandState, ControllerCommands, NoStaging, Permissions};
    use ascii_ipc::{
        Client, ControllerPipe, ControllerRendezvous, ControllerService, DiscoveryAuthority, Error,
        Operation, Outcome, TrustedController,
    };
    use serde_json::json;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    const NAMESPACE_VARIABLE: &str = "ASCIIWALL_DISCOVERY_FIXTURE_NAMESPACE";
    static NEXT: AtomicU32 = AtomicU32::new(0);

    fn namespace() -> String {
        format!(
            "disc-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn commands() -> Arc<ControllerCommands> {
        Arc::new(ControllerCommands::new(
            CommandState::new(vec!["d1".into(), "d2".into()]).unwrap(),
            Permissions::ALL,
            NoStaging,
        ))
    }

    fn this_image() -> TrustedController {
        TrustedController::new(std::env::current_exe().unwrap()).unwrap()
    }

    fn other_image() -> TrustedController {
        let system = std::env::var_os("SystemRoot").expect("SystemRoot is set");
        TrustedController::new(std::path::Path::new(&system).join(r"System32\cmd.exe")).unwrap()
    }

    fn displays(rendezvous: &ControllerRendezvous) -> serde_json::Value {
        let mut client = Client::connect_within(rendezvous, Duration::from_secs(2)).unwrap();
        let request = client.session().request(
            "discovery.displays".into(),
            0,
            Operation::DisplaysList,
            None,
            json!({}),
        );
        match client.execute(&request, |_| {}).unwrap() {
            Ok(Outcome::Succeeded { result, .. }) => result,
            other => panic!("unexpected outcome {other:?}"),
        }
    }

    #[test]
    fn discovery_pins_the_running_controller_without_a_launcher() {
        let application = namespace();
        let service = ControllerService::start(&application, commands()).unwrap();
        assert!(service.discovery_error().is_none());
        let discovered = ControllerRendezvous::discover(&application, &this_image()).unwrap();
        assert_eq!(displays(&discovered)["displays"], json!(["d1", "d2"]));
        // Discovery is repeatable: every CLI invocation discovers afresh.
        let again = ControllerRendezvous::discover(&application, &this_image()).unwrap();
        assert_eq!(displays(&again)["displays"], json!(["d1", "d2"]));
    }

    #[test]
    fn an_untrusted_controller_image_is_rejected_before_any_hello() {
        let application = namespace();
        let _service = ControllerService::start(&application, commands()).unwrap();
        assert!(matches!(
            ControllerRendezvous::discover(&application, &other_image()),
            Err(Error::UnauthorizedPeer)
        ));
    }

    #[test]
    fn an_absent_or_stopped_controller_is_not_discoverable() {
        let application = namespace();
        assert!(matches!(
            ControllerRendezvous::discover(&application, &this_image()),
            Err(Error::Io(_))
        ));
        let service = ControllerService::start(&application, commands()).unwrap();
        ControllerRendezvous::discover(&application, &this_image()).unwrap();
        drop(service);
        assert!(matches!(
            ControllerRendezvous::discover(&application, &this_image()),
            Err(Error::Io(_))
        ));
        // The namespace is released: a new controller can take over.
        let _replacement = ControllerService::start(&application, commands()).unwrap();
        ControllerRendezvous::discover(&application, &this_image()).unwrap();
    }

    #[test]
    fn the_controller_is_single_instance_per_principal() {
        let application = namespace();
        let _first = ControllerService::start(&application, commands()).unwrap();
        assert!(matches!(
            ControllerService::start(&application, commands()),
            Err(Error::ControllerOccupied)
        ));
    }

    #[test]
    fn an_occupied_discovery_name_fails_closed_without_adopting_it() {
        let application = namespace();
        let first = ControllerPipe::bind(&application).unwrap();
        let _authority = DiscoveryAuthority::publish(&first, &application).unwrap();
        // A second publisher (standing in for an occupant of the fixed name) cannot take over.
        let other = ControllerPipe::bind(&format!("{application}-x")).unwrap();
        assert!(DiscoveryAuthority::publish(&other, &application).is_err());
    }

    #[test]
    fn invalid_namespaces_are_rejected() {
        for bad in ["", "Upper", "has space", &"x".repeat(41)] {
            assert!(matches!(
                ControllerRendezvous::discover(bad, &this_image()),
                Err(Error::InvalidNamespace)
            ));
        }
    }

    fn spawn_fixture(application: &str) -> Child {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "windows::separate_controller_fixture",
                "--nocapture",
            ])
            .env(NAMESPACE_VARIABLE, application)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn discover_within(application: &str, limit: Duration) -> ControllerRendezvous {
        let deadline = Instant::now() + limit;
        loop {
            match ControllerRendezvous::discover(application, &this_image()) {
                Ok(rendezvous) => return rendezvous,
                Err(error) if Instant::now() < deadline => {
                    let _ = error;
                    thread::sleep(Duration::from_millis(50));
                }
                Err(error) => panic!("controller never became discoverable: {error}"),
            }
        }
    }

    #[test]
    fn a_separate_process_discovers_queries_and_quits_the_controller() {
        let application = namespace();
        let mut child = spawn_fixture(&application);
        let rendezvous = discover_within(&application, Duration::from_secs(20));
        assert_eq!(displays(&rendezvous)["displays"], json!(["d1", "d2"]));
        let mut client = Client::connect_within(&rendezvous, Duration::from_secs(2)).unwrap();
        let quit = client.session().request(
            "discovery.quit".into(),
            0,
            Operation::ControllerQuit,
            None,
            json!({}),
        );
        assert!(matches!(
            client.execute(&quit, |_| {}).unwrap(),
            Ok(Outcome::Succeeded { .. })
        ));
        drop(client);
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "controller did not quit");
            thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "fixture exit {status:?}");
        // Its endpoint died with it; a stale route cannot be discovered.
        assert!(ControllerRendezvous::discover(&application, &this_image()).is_err());
    }

    #[test]
    fn a_killed_controller_leaves_no_discoverable_endpoint() {
        let application = namespace();
        let mut child = spawn_fixture(&application);
        let rendezvous = discover_within(&application, Duration::from_secs(20));
        child.kill().unwrap();
        child.wait().unwrap();
        // The pinned process exited: the old rendezvous is stale and cannot connect.
        assert!(matches!(
            Client::connect(&rendezvous),
            Err(Error::Disconnected)
        ));
        assert!(matches!(
            ControllerRendezvous::discover(&application, &this_image()),
            Err(Error::Io(_))
        ));
    }

    #[test]
    #[ignore = "private separate-controller subprocess fixture"]
    fn separate_controller_fixture() {
        let application = std::env::var(NAMESPACE_VARIABLE).expect("namespace is inherited");
        let handler = commands();
        let service = ControllerService::start(&application, Arc::clone(&handler)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if handler.state().is_some_and(|state| state.quit_requested()) {
                drop(service);
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("fixture was not asked to quit");
    }
}
