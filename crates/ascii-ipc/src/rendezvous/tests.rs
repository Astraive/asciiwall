use std::io::{BufRead, BufReader, Write, stdout};
use std::os::windows::io::AsHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::ERROR_NO_DATA;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::*;
use crate::transport::Pipe;
use crate::windows_job::wait_process;
use crate::{Client, ClientHello, ControllerPipe};

const FIXTURE: &str = "rendezvous::tests::independent_endpoint_fixture";
const ARGUMENT: &str = "rendezvous-fixture-";
const READY: &str = "RENDEZVOUS_READY=";
const FIXTURE_LIFETIME: Duration = Duration::from_secs(15);
const FIXTURE_WAIT: Duration = Duration::from_secs(5);

struct Fixture {
    child: Child,
    process: OwnedHandle,
    reader: Option<thread::JoinHandle<()>>,
    route: String,
}

impl Fixture {
    fn start(mode: &str, value: &str) -> Self {
        let marker = format!("{ARGUMENT}{mode}:{value}");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                FIXTURE,
                "--nocapture",
                "--skip",
                marker.as_str(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let process = child.as_handle().try_clone_to_owned().unwrap();
        let output = child.stdout.take().unwrap();
        let (ready, receive) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || {
            let mut ready = Some(ready);
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Some(value) = line.strip_prefix(READY)
                    && let Some(ready) = ready.take()
                {
                    let _ = ready.send(value.to_owned());
                }
            }
        });
        let route = match receive.recv_timeout(FIXTURE_WAIT) {
            Ok(route) => route,
            Err(error) => {
                let _ = child.kill();
                if wait_process(&process, FIXTURE_WAIT).unwrap() {
                    child.wait().unwrap();
                    reader.join().unwrap();
                }
                panic!("private process did not announce readiness: {error}");
            }
        };
        Self {
            child,
            process,
            reader: Some(reader),
            route,
        }
    }

    fn finish(mut self) {
        assert!(
            wait_process(&self.process, FIXTURE_WAIT).unwrap(),
            "private fixture must exit"
        );
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        if matches!(wait_process(&self.process, FIXTURE_WAIT), Ok(true)) {
            let _ = self.child.wait();
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
        }
    }
}

#[test]
fn exclusive_namespace_elects_one_process_and_releases_on_owned_controller_death() {
    let name = format!("ascii-ipc-election-{}", std::process::id());
    let mut original = Fixture::start("controller", &name);
    let old =
        ControllerRendezvous::from_launcher(&original.route, original.process.try_clone().unwrap())
            .unwrap();
    assert!(
        ControllerPipe::bind(&name).is_err(),
        "a separate running process holds the election"
    );
    drop(Client::connect(&old).unwrap());
    // Kill only our original fixture, exercising kernel cleanup without Rust destructors.
    original.child.kill().unwrap();
    assert!(wait_process(&original.process, FIXTURE_WAIT).unwrap());
    original.child.wait().unwrap();
    let mut replacement = ControllerPipe::bind(&name).unwrap();
    assert_ne!(original.route, replacement.endpoint_token());
    assert!(matches!(Client::connect(&old), Err(Error::Disconnected)));
    let rendezvous = replacement.rendezvous().unwrap();
    thread::scope(|scope| {
        let (close, wait) = mpsc::sync_channel(1);
        let accept = scope.spawn(move || {
            let connection = replacement.accept().unwrap();
            wait.recv_timeout(FIXTURE_WAIT).unwrap();
            drop(connection);
        });
        let client = Client::connect(&rendezvous).unwrap();
        assert!(!client.session().id().is_empty());
        close.send(()).unwrap();
        accept.join().unwrap();
    });
}

#[test]
fn a_squatter_on_a_stale_route_cannot_receive_a_hello_or_prevent_fresh_bind() {
    let name = format!("ascii-ipc-stale-route-{}", std::process::id());
    let original = ControllerPipe::bind(&name).unwrap();
    let route = original.endpoint_token().to_owned();
    let old = original.rendezvous().unwrap();
    drop(original); // Process remains live; only this listener and its election went away.
    let squatter = Fixture::start("stale-pipe", &route);
    assert_eq!(squatter.route, route);
    let replacement = ControllerPipe::bind(&name).unwrap();
    assert_ne!(replacement.endpoint_token(), route);
    assert!(matches!(
        Client::connect(&old),
        Err(Error::UnauthorizedPeer)
    ));
    squatter.finish();
}

#[test]
fn an_occupied_election_without_a_pipe_is_not_adopted_or_destroyed() {
    let name = format!("ascii-ipc-election-only-{}", std::process::id());
    let occupant = Fixture::start("election-only", &name);
    assert!(ControllerPipe::bind(&name).is_err());
    assert!(!wait_process(&occupant.process, Duration::ZERO).unwrap());
    assert!(
        ControllerPipe::bind(&name).is_err(),
        "a failed contender did not release the occupant's claim"
    );
}

#[test]
#[ignore = "test-owned independent controller and stale pipe fixture"]
fn independent_endpoint_fixture() {
    let marker = std::env::args()
        .find_map(|arg| arg.strip_prefix(ARGUMENT).map(str::to_owned))
        .unwrap();
    let (mode, value) = marker.split_once(':').unwrap();
    match mode {
        "controller" => {
            let mut controller = ControllerPipe::bind(value).unwrap();
            println!("{READY}{}", controller.endpoint_token());
            stdout().flush().unwrap();
            let conn = controller.accept().unwrap();
            thread::sleep(FIXTURE_LIFETIME);
            drop(conn);
        }
        "stale-pipe" => {
            validate_route(value).unwrap();
            let principal = Principal::current().unwrap();
            let mut pipe = Pipe::bind(&principal, value).unwrap();
            println!("{READY}{value}");
            stdout().flush().unwrap();
            match pipe.accept() {
                Ok(()) => assert!(matches!(
                    pipe.receive::<ClientHello>(|_| panic!(
                        "client wrote before authenticating us"
                    )),
                    Err(Error::Io(_))
                )),
                // Verification may close the client before the fixture calls ConnectNamedPipe.
                Err(Error::Io(error)) if error.raw_os_error() == Some(ERROR_NO_DATA as i32) => (),
                Err(error) => panic!("fixture pipe never saw the wrong-owner connect: {error}"),
            }
        }
        "election-only" => {
            let _held = Election::claim(&Principal::current().unwrap(), value).unwrap();
            println!("{READY}{value}");
            stdout().flush().unwrap();
            thread::sleep(FIXTURE_LIFETIME);
        }
        _ => panic!("unknown fixture selector"),
    }
}
