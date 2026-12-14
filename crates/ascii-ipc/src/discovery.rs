//! Trusted discovery of a running controller by a separately launched client (SEC-001).
//!
//! A controller's control pipe has a fresh random route, and a route is never a credential: a
//! client must also hold the actual controller process to authenticate the pipe server. A child
//! host receives both from its launcher. A separately started CLI has no launcher, so this module
//! is its discovery authority:
//!
//! * The controller that won the per-principal election binds one fixed discovery pipe whose name
//!   is derived from the full principal (user, logon session, terminal session, integrity and
//!   elevation). It uses the same logon-SID DACL and first-instance rule as the control pipe, and
//!   it answers only a client whose OS-reported token is that same principal.
//! * The client never trusts the name, a file or a PID. It pins the kernel-reported pipe server
//!   process with a query/synchronize handle, requires that process's primary token to be its own
//!   principal, requires its kernel image path to be the [`TrustedController`] executable, and
//!   only then sends a hello. After the reply it re-reads the server process from the pipe, so the
//!   same live process answered after it was pinned (a reused PID cannot pass).
//! * The reply carries only the control route. [`crate::Client::connect`] then verifies that the
//!   control pipe is served by that same pinned process before any request is written.
//!
//! A different user or integrity level can at worst occupy the fixed name first: the controller
//! then reports discovery as unavailable and clients get an unauthorized-peer error. Nothing is
//! adopted from an occupant. As with the control pipe, an equally privileged same-user process is
//! out of scope.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::controller::validate_namespace;
use crate::peer::{ControllerProcess, PeerIdentity, Principal};
use crate::transport::Pipe;
use crate::{ControllerPipe, ControllerRendezvous, Error, PROTOCOL_VERSION};

/// Version of the discovery exchange itself, independent of the control protocol.
pub const DISCOVERY_VERSION: u32 = 1;
/// Upper bound on a discovery hello or reply.
const DISCOVERY_FRAME_BYTES: usize = 512;
/// The owner re-checks its stop flag at least this often while idle.
const ACCEPT_SLICE: Duration = Duration::from_millis(200);
/// How long a client waits for a busy discovery instance to be re-armed.
const BUSY_WAIT: Duration = Duration::from_secs(2);
const ERROR_PIPE_BUSY: i32 = 231;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoveryHello {
    discovery_version: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoveryReply {
    discovery_version: u32,
    protocol_version: u16,
    route: String,
}

/// The executable a client accepts as its controller. The comparison uses the kernel's image path
/// of the pinned process, both sides resolved to their final file-system path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustedController {
    image: PathBuf,
}

impl TrustedController {
    /// `image` must be an absolute path to an existing executable.
    pub fn new(image: impl Into<PathBuf>) -> Result<Self, Error> {
        let image = image.into();
        if !image.is_absolute() {
            return Err(Error::InvalidExecutable);
        }
        let image = std::fs::canonicalize(&image).map_err(|_| Error::InvalidExecutable)?;
        if !image.is_file() {
            return Err(Error::InvalidExecutable);
        }
        Ok(Self { image })
    }

    /// The executable named `file_name` in the directory of the current executable, which is how
    /// the installed CLI finds the desktop controller shipped next to it.
    pub fn sibling(file_name: &str) -> Result<Self, Error> {
        let name = Path::new(file_name);
        if name.components().count() != 1 || name.file_name().is_none() {
            return Err(Error::InvalidExecutable);
        }
        let current = std::env::current_exe().map_err(|_| Error::InvalidExecutable)?;
        let directory = current.parent().ok_or(Error::InvalidExecutable)?;
        Self::new(directory.join(name))
    }

    /// The resolved trusted image path.
    #[must_use]
    pub fn image(&self) -> &Path {
        &self.image
    }

    fn matches(&self, actual: &Path) -> bool {
        std::fs::canonicalize(actual).is_ok_and(|actual| same_path(&actual, &self.image))
    }
}

/// Windows file names are case-insensitive; compare the final paths without the verbatim prefix.
fn same_path(left: &Path, right: &Path) -> bool {
    fn key(path: &Path) -> String {
        let text = path.to_string_lossy();
        text.strip_prefix(r"\\?\")
            .unwrap_or(&text)
            .chars()
            .flat_map(char::to_lowercase)
            .collect()
    }
    key(left) == key(right)
}

/// Serves the discovery pipe of one bound controller on a dedicated owner thread. Dropping it
/// stops the thread within one accept slice plus at most one bounded exchange.
pub struct DiscoveryAuthority {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl DiscoveryAuthority {
    /// Publishes `pipe`'s route to same-principal clients. Call it in the process that bound
    /// `pipe`, with the same trusted `application` namespace. An occupied discovery name fails
    /// closed: nothing is adopted and the control pipe keeps working for launched hosts.
    pub fn publish(pipe: &ControllerPipe, application: &str) -> Result<Self, Error> {
        validate_namespace(application)?;
        let principal = Principal::current()?;
        let mut server = Pipe::bind_named(&principal, &principal.discovery_name(application))?;
        let route = pipe.endpoint_token().to_owned();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("asciiwall-ipc-discovery".into())
            .spawn(move || {
                while !flag.load(Ordering::Acquire) {
                    if server.accept_within(ACCEPT_SLICE).is_err() {
                        continue;
                    }
                    // Any failure only ends this one exchange; the instance is re-armed.
                    let _ = answer(&mut server, &principal, &route);
                    server.disconnect();
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for DiscoveryAuthority {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn answer(server: &mut Pipe, principal: &Principal, route: &str) -> Result<(), Error> {
    // The OS-reported writer of this message must be exactly the controller's principal before
    // its body is read or anything is disclosed.
    let hello: DiscoveryHello = server.receive_limited(DISCOVERY_FRAME_BYTES, |pipe| {
        PeerIdentity::authenticate(pipe, principal).map(|_| ())
    })?;
    // Always reply with our versions; the client decides compatibility.
    let _ = hello.discovery_version;
    server.send(&DiscoveryReply {
        discovery_version: DISCOVERY_VERSION,
        protocol_version: PROTOCOL_VERSION,
        route: route.to_owned(),
    })?;
    // Disconnecting discards unread data: give the client its bounded window to read and close.
    server.wait_for_client_at_limit();
    Ok(())
}

impl ControllerRendezvous {
    /// Discovers the running controller of `application` for the current principal and pins it.
    ///
    /// Errors: an absent endpoint is [`Error::Io`] (pipe not found); a server that exited is
    /// [`Error::Disconnected`]; a server of another principal or another executable is
    /// [`Error::UnauthorizedPeer`]; an incompatible discovery or control protocol is
    /// [`Error::IncompatibleVersion`]. Nothing is written before the server is pinned and checked.
    pub fn discover(application: &str, trusted: &TrustedController) -> Result<Self, Error> {
        validate_namespace(application)?;
        let principal = Principal::current()?;
        let name = principal.discovery_name(application);
        let deadline = Instant::now() + BUSY_WAIT;
        let mut pipe = loop {
            match Pipe::open_named(&name) {
                Ok(pipe) => break pipe,
                Err(Error::Io(error))
                    if error.raw_os_error() == Some(ERROR_PIPE_BUSY)
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(error) => return Err(error),
            }
        };
        let owner = ControllerProcess::pin_pipe_server(pipe.raw(), &principal)?;
        if !trusted.matches(&owner.image_path()?) {
            return Err(Error::UnauthorizedPeer);
        }
        pipe.send(&DiscoveryHello {
            discovery_version: DISCOVERY_VERSION,
        })?;
        let reply: DiscoveryReply =
            pipe.receive_limited(DISCOVERY_FRAME_BYTES, |_| owner.ensure_alive())?;
        if reply.discovery_version != DISCOVERY_VERSION
            || reply.protocol_version != PROTOCOL_VERSION
        {
            return Err(Error::IncompatibleVersion);
        }
        // The same live, pinned process answered after it was pinned.
        owner.verify(pipe.raw(), &principal)?;
        drop(pipe);
        Self::from_pinned(&reply.route, owner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_controller_requires_an_absolute_existing_file() {
        assert!(matches!(
            TrustedController::new("relative.exe"),
            Err(Error::InvalidExecutable)
        ));
        let missing = std::env::temp_dir().join(format!("absent-{}.exe", std::process::id()));
        assert!(matches!(
            TrustedController::new(&missing),
            Err(Error::InvalidExecutable)
        ));
        assert!(matches!(
            TrustedController::sibling(r"..\escape.exe"),
            Err(Error::InvalidExecutable)
        ));
        let current = std::env::current_exe().unwrap();
        let trusted = TrustedController::new(&current).unwrap();
        assert!(trusted.matches(&current));
        let upper = PathBuf::from(current.to_string_lossy().to_uppercase());
        assert!(
            trusted.matches(&upper),
            "Windows paths compare case-insensitively"
        );
    }

    #[test]
    fn discovery_names_differ_by_application_and_are_not_routes() {
        let principal = Principal::current().unwrap();
        let first = principal.discovery_name("desktop");
        let second = principal.discovery_name("desktop-test");
        assert_ne!(first, second);
        assert_eq!(first, principal.discovery_name("desktop"));
        assert!(first.starts_with("asciiwall-discovery-v1-"));
        assert_eq!(first.len(), "asciiwall-discovery-v1-".len() + 32);
    }
}
