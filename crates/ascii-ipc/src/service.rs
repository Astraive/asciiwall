//! Production controller loop: one authenticated control pipe, its trusted discovery authority and
//! a first-party [`Handler`], owned by a dedicated pipe thread (SEC-001).
//!
//! The application keeps its UI and native host on their own threads. It shares the handler (for
//! example [`crate::commands::ControllerCommands`]) through an [`Arc`] and polls the state the
//! handler publishes; the pipe owner never calls into UI or native callbacks.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use crate::{Client, ControllerPipe, ControllerRendezvous, DiscoveryAuthority, Error, Handler};

/// A running controller endpoint. Dropping it stops accepting clients and joins the pipe owner.
pub struct ControllerService {
    stop: Arc<AtomicBool>,
    rendezvous: ControllerRendezvous,
    worker: Option<JoinHandle<()>>,
    discovery: Result<DiscoveryAuthority, Error>,
}

impl ControllerService {
    /// Binds `application`'s per-principal controller election and pipe, publishes it through the
    /// discovery authority, and serves `handler` until dropped.
    ///
    /// Fails with [`Error::ControllerOccupied`] when another controller of this principal already
    /// owns the namespace, which makes the controller single-instance. A discovery failure does not
    /// fail the service; see [`Self::discovery_error`].
    pub fn start<H>(application: &str, handler: Arc<H>) -> Result<Self, Error>
    where
        H: Handler + Send + Sync + 'static,
    {
        let mut pipe = ControllerPipe::bind(application)?;
        let discovery = DiscoveryAuthority::publish(&pipe, application);
        let rendezvous = pipe.rendezvous()?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("asciiwall-ipc-controller".into())
            .spawn(move || {
                while !flag.load(Ordering::Acquire) {
                    let Ok(mut connection) = pipe.accept() else {
                        continue;
                    };
                    // Serve the connected client until it closes or its bounded I/O window
                    // ends, even after a stop request: disconnecting earlier would discard a
                    // final outcome (for example a quit receipt) the client has not read yet.
                    while connection.serve_next(handler.as_ref()).is_ok() {}
                }
            })?;
        Ok(Self {
            stop,
            rendezvous,
            worker: Some(worker),
            discovery,
        })
    }

    /// A process-pinned rendezvous to this controller, for in-process clients and tests.
    #[must_use]
    pub const fn rendezvous(&self) -> &ControllerRendezvous {
        &self.rendezvous
    }

    /// Why separately started clients cannot discover this controller, if they cannot.
    #[must_use]
    pub fn discovery_error(&self) -> Option<&Error> {
        self.discovery.as_ref().err()
    }
}

impl Drop for ControllerService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake a pending accept with an authenticated same-process client; it sends no request.
        drop(Client::connect_within(
            &self.rendezvous,
            std::time::Duration::from_secs(1),
        ));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
