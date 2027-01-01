//! Local IPC framing and ownership contracts. The Windows transport uses real, local-only named
//! pipes. [`ControllerService`] is the production controller loop and [`DiscoveryAuthority`] /
//! [`ControllerRendezvous::discover`] let a separately started CLI find and authenticate it. No
//! Unix endpoint is provided (macOS/Linux are deferred).

pub mod app_feed;
pub mod commands;
pub mod composition;
#[cfg(windows)]
mod controller;
#[cfg(windows)]
mod discovery;
mod envelope;
mod handles;
#[cfg(windows)]
mod job;
#[cfg(windows)]
mod peer;
#[cfg(windows)]
mod rendezvous;
#[cfg(windows)]
mod section;
#[cfg(windows)]
mod service;
mod supervisor;
#[cfg(windows)]
mod transport;
#[cfg(windows)]
mod windows_job;

#[cfg(windows)]
pub use controller::{AuthorizedScope, Client, ControllerPipe, Handler, ServerConnection};
#[cfg(windows)]
pub use discovery::{DISCOVERY_VERSION, DiscoveryAuthority, TrustedController};
pub use envelope::{
    Acknowledgement, ClientHello, Envelope, Failure, MAX_CONTROL_BYTES, MAX_JSON_DEPTH, Operation,
    Outcome, PROTOCOL_VERSION, Rejection, Response, Session, checked_body_len, decode_body,
    encode_frame,
};
pub use handles::{FrameError, FrameSlots, FrameTimestampRange};
#[cfg(windows)]
pub use job::JobContext;
#[cfg(windows)]
pub use peer::PeerIdentity;
#[cfg(windows)]
pub use rendezvous::ControllerRendezvous;
#[cfg(windows)]
pub use section::{FrameLayout, FrameLease, FrameReceiver, FrameSender, SectionError};
#[cfg(windows)]
pub use service::ControllerService;
pub use supervisor::{
    ApprovedLayout, HostError, HostState, HostSupervisor, HostTicket, MAX_SUPERVISED_HOSTS,
    RestartDecision, RestartPolicy,
};
#[cfg(windows)]
pub use windows_job::OwnedHost;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Json(serde_json::Error),
    InvalidFrame,
    MessageTooLarge,
    Nesting,
    UnauthorizedPeer,
    IncompatibleVersion,
    EntropyUnavailable,
    Disconnected,
    TimedOut,
    InvalidProgress,
    InvalidNamespace,
    InvalidEndpoint,
    ControllerOccupied,
    InvalidExecutable,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "local IPC I/O failed: {error}"),
            Self::Json(_) => f.write_str("invalid control JSON"),
            Self::InvalidFrame => f.write_str("invalid control frame"),
            Self::MessageTooLarge => f.write_str("control frame exceeds 1 MiB"),
            Self::Nesting => f.write_str("control JSON nesting exceeds the protocol limit"),
            Self::UnauthorizedPeer => f.write_str("unauthorized local IPC peer"),
            Self::IncompatibleVersion => f.write_str("incompatible IPC protocol version"),
            Self::EntropyUnavailable => f.write_str("cannot issue a random IPC identifier"),
            Self::Disconnected => f.write_str("IPC connection disconnected"),
            Self::TimedOut => f.write_str("local IPC I/O deadline elapsed"),
            Self::InvalidProgress => {
                f.write_str("progress must strictly increase from 0 through 99")
            }
            Self::InvalidNamespace => f.write_str("invalid application pipe namespace"),
            Self::InvalidEndpoint => {
                f.write_str("invalid controller rendezvous endpoint or bootstrap")
            }
            Self::ControllerOccupied => {
                f.write_str("controller election namespace is already occupied")
            }
            Self::InvalidExecutable => {
                f.write_str("invalid absolute executable path or command line")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
