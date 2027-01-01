use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use ascii_core::{AssignmentId, CancellationToken};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::envelope::{MAX_RESULT_BYTES, encode_frame_limited, valid_request_id};
use crate::job::{JobContext, Stop};
use crate::peer::{ControllerProcess, PeerIdentity, Principal, accept_session, random_id};
use crate::rendezvous::{Election, bootstrap_argument, current_controller_handle};
use crate::transport::Pipe;
use crate::{
    Acknowledgement, ClientHello, ControllerRendezvous, Envelope, Error, Failure, Operation,
    Outcome, OwnedHost, PROTOCOL_VERSION, Rejection, Response, Session,
};

const CONTROL_POLL: Duration = Duration::from_millis(20);
const MAX_JOB_TIME: Duration = Duration::from_secs(120);
const CLEANUP_GRACE: Duration = Duration::from_secs(5);
// Time for the trusted worker's short cleanup/commit and delivery of the last frames.
const FINAL_DELIVERY_GRACE: Duration = Duration::from_secs(15);
const MAX_REQUESTS_PER_CONNECTION: u8 = 32;
const JOURNAL_ENTRIES: usize = 256;
const REPLAY_WINDOW: Duration = Duration::from_secs(60);

/// Authoritative live scope of a new operation, resolved after permission and payload checks.
#[derive(Clone, Copy, Debug)]
pub struct AuthorizedScope {
    pub generation: u64,
    pub revision: Option<u64>,
}

/// Trusted application code. Authorization and scope lookup run on the pipe owner, and must
/// not wait on the worker, UI or native callbacks. Execution runs on the sole job worker.
pub trait Handler: Sync {
    /// Checks current permission for the authenticated peer and validates this payload, including
    /// a `job.cancel` control and a request that would only read a cached result. Must not depend
    /// on live assignment state: the operation being replayed may have retired it.
    fn authorize(
        &self,
        peer: &PeerIdentity,
        operation: Operation,
        payload: &Value,
    ) -> Result<(), Rejection>;

    /// Resolves authoritative live state for a new application request, never replay or cancel.
    fn resolve_scope(
        &self,
        operation: Operation,
        payload: &Value,
    ) -> Result<AuthorizedScope, Rejection>;

    /// Stage work in bounded, cooperative units. Poll or pass the cancellation token into core
    /// work and release staging before returning. Mutations must recheck revision and generation
    /// under the authoritative state owner and acquire `job.begin_commit()` before publishing.
    fn execute(&self, operation: Operation, envelope: &Envelope, job: &JobContext) -> Outcome;
}

struct StopOnDrop<'a>(&'a JobContext);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.stop(Stop::Disconnected);
    }
}

struct JournalEntry {
    digest: [u8; 32],
    encoded_final: Vec<u8>,
    finished: Instant,
}

/// One pipe instance per application namespace and interactive Windows principal. This object
/// owns the sole server handle and replay journal even when individual clients disconnect.
pub struct ControllerPipe {
    pipe: Pipe,
    principal: Principal,
    route: String,
    journal: HashMap<String, JournalEntry>,
    retiring_frame: Option<crate::section::RetirementWatch>,
    // Close the first-instance pipe before releasing the election.
    _election: Election,
}

impl ControllerPipe {
    /// `application` is a stable name from trusted application code, never package metadata.
    pub fn bind(application: &str) -> Result<Self, Error> {
        validate_namespace(application)?;
        let principal = Principal::current()?;
        let election = Election::claim(&principal, application)?;
        let route = random_id()?;
        let pipe = Pipe::bind(&principal, &route)?;
        Ok(Self {
            pipe,
            principal,
            route,
            journal: HashMap::new(),
            retiring_frame: None,
            _election: election,
        })
    }

    /// Returns the already-bound route for transfer over a trusted launcher's private channel.
    /// A separately obtained route, by itself, is not authority to name a controller process.
    #[must_use]
    pub fn endpoint_token(&self) -> &str {
        &self.route
    }

    /// Forms a process-pinned rendezvous in the process that actually bound this listener.
    pub fn rendezvous(&self) -> Result<ControllerRendezvous, Error> {
        ControllerRendezvous::from_launcher(&self.route, current_controller_handle(false)?)
    }

    /// Appends one bootstrap argument for the controller-selected, first-party host. Only its
    /// query/wait controller handle is allow-listed for inheritance; the job and pipe stay local.
    pub fn spawn_host(
        &self,
        assignment: AssignmentId,
        executable: &Path,
        args: &[OsString],
    ) -> Result<OwnedHost, Error> {
        let inherited = current_controller_handle(true)?;
        let argument = bootstrap_argument(&self.route, &inherited);
        OwnedHost::spawn_inheriting(
            assignment,
            executable,
            args,
            OsStr::new(&argument),
            &inherited,
        )
    }

    /// Waits up to five seconds for a local client, then accepts only an OS-authenticated hello.
    pub fn accept(&mut self) -> Result<ServerConnection<'_>, Error> {
        if let Some(retiring) = &self.retiring_frame {
            if retiring.pending() {
                return Err(Error::TimedOut);
            }
            self.retiring_frame = None;
        }
        self.pipe.accept()?;
        let accepted = (|| {
            let mut peer = None;
            let hello = self.pipe.receive(|pipe| {
                peer = Some(PeerIdentity::authenticate(pipe, &self.principal)?);
                Ok(())
            })?;
            let peer = peer.ok_or(Error::UnauthorizedPeer)?;
            let session = accept_session(&peer, hello)?;
            self.pipe.send(&session)?;
            Ok((peer, session))
        })();
        match accepted {
            Ok((peer, session)) => Ok(ServerConnection {
                controller: self,
                peer,
                session,
                remaining: MAX_REQUESTS_PER_CONNECTION,
                closed: false,
            }),
            Err(error) => {
                self.pipe.disconnect();
                Err(error)
            }
        }
    }

    fn remember(
        &mut self,
        id: &str,
        digest: [u8; 32],
        outcome: &Outcome,
        commit_started: bool,
        limit: usize,
    ) -> Result<(), Error> {
        let mut encoded_final = Vec::new();
        if encode_outcome(&mut encoded_final, id, outcome, limit).is_err() {
            let bounded = match outcome {
                Outcome::Succeeded { revision, .. } if commit_started => {
                    Outcome::SucceededWithoutResult {
                        revision: *revision,
                    }
                }
                _ => Outcome::Failed {
                    reason: Failure::ResultTooLarge,
                },
            };
            encode_outcome(&mut encoded_final, id, &bounded, MAX_RESULT_BYTES)?;
        }
        // Only the pipe owner can insert, and admission reserved space before either job
        // or cancel could be accepted. Record before making any attempt at final delivery.
        self.journal.insert(
            id.into(),
            JournalEntry {
                digest,
                encoded_final,
                finished: Instant::now(),
            },
        );
        Ok(())
    }

    fn send_final(&self, id: &str) -> Result<(), Error> {
        self.pipe.send_encoded(&self.journal[id].encoded_final)
    }
}

pub struct ServerConnection<'a> {
    controller: &'a mut ControllerPipe,
    peer: PeerIdentity,
    session: Session,
    remaining: u8,
    closed: bool,
}

impl ServerConnection<'_> {
    pub(crate) fn frame_attach_request(&mut self) -> Result<Envelope, Error> {
        if self.closed || self.remaining != MAX_REQUESTS_PER_CONNECTION {
            return Err(Error::Disconnected);
        }
        self.frame_receive()
    }

    pub(crate) fn frame_check_link(&self) -> Result<(), Error> {
        self.peer.ensure_alive()?;
        self.controller.pipe.readable()?;
        Ok(())
    }

    pub(crate) fn retire_frame_host(
        &mut self,
        host: crate::OwnedHost,
        charge: ascii_runtime::MemoryPermit,
        reservation: crate::section::RetirementReservation,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.close();
        match reservation.retire(host, charge, timeout) {
            Ok(()) => Ok(()),
            Err((error, watch)) => {
                self.controller.retiring_frame = Some(watch);
                Err(error)
            }
        }
    }

    pub(crate) fn frame_receive<T: serde::de::DeserializeOwned>(&mut self) -> Result<T, Error> {
        let controller = &mut *self.controller;
        controller
            .pipe
            .receive_limited(crate::section::FRAME_METADATA_BYTES, |pipe| {
                self.peer.verify_message(pipe, &controller.principal)
            })
    }

    pub(crate) fn frame_send<T: serde::Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.peer.ensure_alive()?;
        self.controller.pipe.send(value)
    }

    pub(crate) fn frame_peer(&self) -> &PeerIdentity {
        &self.peer
    }

    pub(crate) fn frame_session(&self) -> &Session {
        &self.session
    }

    pub(crate) fn deny_frames(&mut self, id: &str, reason: Rejection) -> Result<(), Error> {
        reject(&mut self.controller.pipe, id, reason)?;
        self.controller.pipe.wait_for_client_at_limit();
        Ok(())
    }

    pub(crate) fn accept_frames_request(&mut self, id: &str) -> Result<(), Error> {
        accepted(&mut self.controller.pipe, id, false)
    }

    /// Services one initial envelope and, if it starts a job, its in-flight control traffic.
    pub fn serve_next(&mut self, handler: &impl Handler) -> Result<(), Error> {
        // The last slot can resolve a late cancellation but cannot start more work.
        if self.remaining == 0 {
            if !self.closed {
                self.controller.pipe.wait_for_client_at_limit();
                self.close();
            }
            return Err(Error::Disconnected);
        }
        let result = self.serve(handler);
        if result.is_err() {
            self.remaining = 0;
            self.close();
        }
        result
    }

    fn close(&mut self) {
        if !self.closed {
            self.controller.pipe.disconnect();
            self.closed = true;
        }
    }

    fn receive(&mut self) -> Result<Envelope, Error> {
        if self.remaining == 0 {
            return Err(Error::Disconnected);
        }
        self.remaining -= 1;
        let controller = &mut *self.controller;
        let envelope: Envelope = controller
            .pipe
            .receive(|pipe| self.peer.verify_message(pipe, &controller.principal))?;
        if !valid_request_id(&envelope.request_id) {
            return Err(Error::InvalidFrame);
        }
        Ok(envelope)
    }

    fn authorize_new(
        &mut self,
        handler: &impl Handler,
        envelope: &Envelope,
    ) -> Result<Option<(Operation, [u8; 32])>, Error> {
        let controller = &mut *self.controller;
        let id = envelope.request_id.as_str();
        let refusal = if envelope.protocol_version != PROTOCOL_VERSION {
            Some(Rejection::Version)
        } else if envelope.session_id != self.session.id() {
            Some(Rejection::Session)
        } else {
            None
        };
        if let Some(reason) = refusal {
            reject(&mut controller.pipe, id, reason)?;
            return Ok(None);
        }
        let Some(operation) = Operation::parse(&envelope.operation) else {
            reject(&mut controller.pipe, id, Rejection::Unauthorized)?;
            return Ok(None);
        };
        self.peer.ensure_alive()?;
        let permission = catch_unwind(AssertUnwindSafe(|| {
            handler.authorize(&self.peer, operation, &envelope.payload)
        }))
        .unwrap_or(Err(Rejection::Unauthorized));
        if let Err(reason) = permission {
            reject(&mut controller.pipe, id, reason)?;
            return Ok(None);
        }
        let digest = fingerprint(envelope)?;
        let now = Instant::now();
        if let Some(entry) = controller
            .journal
            .get(id)
            .filter(|entry| now.duration_since(entry.finished) < REPLAY_WINDOW)
        {
            if entry.digest != digest {
                reject(&mut controller.pipe, id, Rejection::IdempotencyConflict)?;
            } else {
                accepted(&mut controller.pipe, id, true)?;
                controller.pipe.send_encoded(&entry.encoded_final)?;
            }
            return Ok(None);
        }
        Ok(Some((operation, digest)))
    }

    fn serve(&mut self, handler: &impl Handler) -> Result<(), Error> {
        let may_start_job = self.remaining > 1;
        let envelope = self.receive()?;
        let Some((operation, digest)) = self.authorize_new(handler, &envelope)? else {
            return Ok(());
        };
        let id = envelope.request_id.as_str();
        if operation == Operation::JobCancel {
            let reason = cancel_target(&envelope)
                .err()
                .unwrap_or(Rejection::NotCancellable);
            return reject(&mut self.controller.pipe, id, reason);
        }
        let controller = &mut *self.controller;
        if !may_start_job {
            return reject(&mut controller.pipe, id, Rejection::Busy);
        }
        // A replay is not a new operation. Resolve live assignment state only for a new ID:
        // e.g. the original Stop may already have retired the assignment and its revision.
        let scope = match handler.resolve_scope(operation, &envelope.payload) {
            Ok(scope) => scope,
            Err(reason) => return reject(&mut controller.pipe, id, reason),
        };
        if (envelope.generation != 0) != operation.is_assignment()
            || envelope.generation != scope.generation
        {
            return reject(&mut controller.pipe, id, Rejection::StaleGeneration);
        }
        match scope.revision {
            Some(current_revision)
                if envelope.expected_revision != Some(current_revision)
                    && (operation.requires_revision() || envelope.expected_revision.is_some()) =>
            {
                return reject(
                    &mut controller.pipe,
                    id,
                    Rejection::RevisionConflict { current_revision },
                );
            }
            None if operation.requires_revision() || envelope.expected_revision.is_some() => {
                // Without an authoritative revision the request has no mutation scope to compare.
                return reject(&mut controller.pipe, id, Rejection::InvalidPayload);
            }
            _ => {}
        }
        let now = Instant::now();
        controller
            .journal
            .retain(|_, entry| now.duration_since(entry.finished) < REPLAY_WINDOW);
        if controller.journal.len() >= JOURNAL_ENTRIES - 1 {
            return reject(&mut controller.pipe, id, Rejection::Busy);
        }

        self.peer.ensure_alive()?;
        if let Err(error) = accepted(&mut controller.pipe, id, false) {
            // A transport failure may be ambiguous to the reader. No work has started.
            controller.remember(
                id,
                digest,
                &Outcome::Failed {
                    reason: Failure::Disconnected,
                },
                false,
                MAX_RESULT_BYTES,
            )?;
            return Err(error);
        }

        // One scoped worker is the entire operation owner: capacity is one, with no pending
        // job queue. This pipe-owning thread remains available to authenticate control frames.
        let deadline = Instant::now() + MAX_JOB_TIME;
        let job = JobContext::new(deadline);
        let (outcome, delivery) = thread::scope(|scope| {
            let _stop = StopOnDrop(&job);
            let worker = thread::Builder::new().spawn_scoped(scope, || {
                match catch_unwind(AssertUnwindSafe(|| {
                    handler.execute(operation, &envelope, &job)
                })) {
                    Ok(outcome) => job.finish(outcome, operation.requires_revision()),
                    Err(_) => job.panicked(),
                }
            });
            let Ok(worker) = worker else {
                return (
                    Outcome::Failed {
                        reason: Failure::OperationFailed,
                    },
                    Ok(()),
                );
            };
            let delivery =
                self.drive_job(handler, id, digest, &job, &worker, deadline + CLEANUP_GRACE);
            if delivery.is_err() {
                // Release the authenticated session promptly. Do not recycle the worker slot
                // or publish a guessed outcome before the trusted worker actually returns.
                job.stop(Stop::Disconnected);
                self.close();
            }
            let outcome = worker.join().unwrap_or_else(|_| job.panicked());
            (outcome, delivery)
        });
        self.controller.remember(
            id,
            digest,
            &outcome,
            job.commit_started(),
            operation.result_limit(),
        )?;
        delivery?;
        let sent = self.controller.send_final(id);
        if operation.is_read_only() {
            // A read is safe to repeat, so its (possibly large) result is not retained for
            // replay once it was handed to the transport.
            self.controller.journal.remove(id);
        }
        sent
    }

    fn drive_job(
        &mut self,
        handler: &impl Handler,
        id: &str,
        digest: [u8; 32],
        job: &JobContext,
        worker: &thread::ScopedJoinHandle<'_, Outcome>,
        cleanup_deadline: Instant,
    ) -> Result<(), Error> {
        let mut last = None;
        loop {
            job.expire();
            if Instant::now() >= cleanup_deadline && !worker.is_finished() {
                return Err(Error::TimedOut);
            }
            self.peer.ensure_alive()?;
            if self.controller.pipe.readable()? {
                let control = self.receive()?;
                self.serve_control(handler, &control, id, digest, job)?;
            }
            let finished = worker.is_finished();
            if job.checkpoint().is_ok()
                && let Some(percent) = job.latest_progress()
                && last != Some(percent)
            {
                self.controller.pipe.send(&Reply::Progress {
                    request_id: id,
                    percent,
                })?;
                last = Some(percent);
            }
            if finished {
                return Ok(());
            }
            thread::sleep(CONTROL_POLL);
        }
    }

    fn serve_control(
        &mut self,
        handler: &impl Handler,
        envelope: &Envelope,
        active: &str,
        active_digest: [u8; 32],
        job: &JobContext,
    ) -> Result<(), Error> {
        let Some((operation, digest)) = self.authorize_new(handler, envelope)? else {
            return Ok(());
        };
        let id = envelope.request_id.as_str();
        let controller = &mut *self.controller;
        if id == active {
            let reason = if digest == active_digest {
                Rejection::Busy
            } else {
                Rejection::IdempotencyConflict
            };
            return reject(&mut controller.pipe, id, reason);
        }
        if operation != Operation::JobCancel {
            return reject(&mut controller.pipe, id, Rejection::Busy);
        }
        let target = match cancel_target(envelope) {
            Ok(target) => target,
            Err(reason) => return reject(&mut controller.pipe, id, reason),
        };
        self.peer.ensure_alive()?;
        job.expire();
        if target != active || !job.stop(Stop::Requested) {
            return reject(&mut controller.pipe, id, Rejection::NotCancellable);
        }
        controller.remember(
            id,
            digest,
            &Outcome::Succeeded {
                revision: None,
                result: Value::Null,
            },
            false,
            MAX_RESULT_BYTES,
        )?;
        accepted(&mut controller.pipe, id, false)?;
        controller.send_final(id)
    }
}

fn cancel_target(envelope: &Envelope) -> Result<&str, Rejection> {
    if envelope.generation != 0 {
        return Err(Rejection::StaleGeneration);
    }
    if envelope.expected_revision.is_some() {
        return Err(Rejection::InvalidPayload);
    }
    envelope
        .payload
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("request_id"))
        .and_then(Value::as_str)
        .filter(|id| valid_request_id(id) && *id != envelope.request_id)
        .ok_or(Rejection::InvalidPayload)
}

impl Drop for ServerConnection<'_> {
    fn drop(&mut self) {
        self.close();
    }
}

/// Client side of one authenticated controller session, with at most one active job.
pub struct Client<'a> {
    pipe: Option<Pipe>,
    owner: &'a ControllerProcess,
    session: Session,
}

enum Exchange {
    Reusable(Result<Outcome, Rejection>),
    Retire(Outcome),
}

impl<'a> Client<'a> {
    pub fn connect(rendezvous: &'a ControllerRendezvous) -> Result<Self, Error> {
        let owner = rendezvous.owner();
        owner.ensure_alive()?;
        let principal = Principal::current()?;
        let mut pipe = Pipe::open(rendezvous.route())?;
        owner.verify(pipe.raw(), &principal)?;
        pipe.send(&ClientHello {
            protocol_version: PROTOCOL_VERSION,
        })?;
        let session: Session = pipe.receive(|_| owner.ensure_alive())?;
        if session.protocol_version != PROTOCOL_VERSION
            || session.id().len() != 32
            || !session.id().bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(Error::InvalidFrame);
        }
        Ok(Self {
            pipe: Some(pipe),
            owner,
            session,
        })
    }

    /// [`Self::connect`], retrying only transient pipe states for at most `wait`: a busy single
    /// instance that the owner has not re-armed yet (231), or an instance that was being closed
    /// or disconnected while this client attached (232, 233). No request has been written at any
    /// of those points, so a retry can never repeat an operation. Every other error is returned.
    pub fn connect_within(
        rendezvous: &'a ControllerRendezvous,
        wait: Duration,
    ) -> Result<Self, Error> {
        const TRANSIENT: [i32; 3] = [231, 232, 233];
        let deadline = Instant::now() + wait;
        loop {
            match Self::connect(rendezvous) {
                Err(Error::Io(error))
                    if error
                        .raw_os_error()
                        .is_some_and(|code| TRANSIENT.contains(&code))
                        && Instant::now() < deadline =>
                {
                    rendezvous.owner().ensure_alive()?;
                    thread::sleep(Duration::from_millis(20));
                }
                result => return result,
            }
        }
    }

    pub(crate) fn into_frame_parts(self) -> Result<(Pipe, &'a ControllerProcess, Session), Error> {
        Ok((
            self.pipe.ok_or(Error::Disconnected)?,
            self.owner,
            self.session,
        ))
    }

    #[must_use]
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Runs one request, with an absolute job deadline independent of progress arrival.
    /// Progress callbacks must return promptly and may miss coalesced intermediate values.
    pub fn execute(
        &mut self,
        request: &Envelope,
        on_progress: impl FnMut(u8),
    ) -> Result<Result<Outcome, Rejection>, Error> {
        self.execute_inner(request, None, on_progress)
    }

    /// This remains a synchronous call; another local thread may signal `signal` while it waits.
    /// Cancellation is sent on this request's authenticated connection, never a second endpoint.
    /// While the request is active, a local signal (e.g. Ctrl+C) sends one authenticated
    /// `job.cancel` on this same connection. Use a fresh ID for that control. Cancellation
    /// races commit: this returns the original job's actual final outcome, not the receipt.
    /// If the original final arrives before the cancel receipt is complete, this returns
    /// that final and closes the connection. Connect again before sending more requests.
    pub fn execute_cancellable(
        &mut self,
        request: &Envelope,
        cancel_id: &str,
        signal: &CancellationToken,
        on_progress: impl FnMut(u8),
    ) -> Result<Result<Outcome, Rejection>, Error> {
        if !valid_request_id(cancel_id)
            || cancel_id == request.request_id
            || request.operation == Operation::JobCancel.name()
        {
            return Err(Error::InvalidFrame);
        }
        self.execute_inner(request, Some((cancel_id, signal)), on_progress)
    }

    fn execute_inner(
        &mut self,
        request: &Envelope,
        cancel: Option<(&str, &CancellationToken)>,
        on_progress: impl FnMut(u8),
    ) -> Result<Result<Outcome, Rejection>, Error> {
        if !valid_request_id(&request.request_id) {
            return Err(Error::InvalidFrame);
        }
        // On an I/O or protocol error (or a panicking application callback), drop the actual
        // pipe promptly instead of leaving a poisoned local connection holding the worker.
        let mut pipe = self.pipe.take().ok_or(Error::Disconnected)?;
        match self.exchange(&mut pipe, request, cancel, on_progress)? {
            Exchange::Reusable(outcome) => {
                self.pipe = Some(pipe);
                Ok(outcome)
            }
            Exchange::Retire(outcome) => Ok(Ok(outcome)),
        }
    }

    fn exchange(
        &self,
        pipe: &mut Pipe,
        request: &Envelope,
        mut cancel: Option<(&str, &CancellationToken)>,
        mut on_progress: impl FnMut(u8),
    ) -> Result<Exchange, Error> {
        self.owner.ensure_alive()?;
        pipe.send(request)?;
        let replayed = match pipe.receive(|_| self.owner.ensure_alive())? {
            Response::Ack {
                request_id,
                acknowledgement,
            } if request_id == request.request_id => match acknowledgement {
                Acknowledgement::Accepted { replayed } => replayed,
                Acknowledgement::Rejected { reason } => return Ok(Exchange::Reusable(Err(reason))),
            },
            _ => return Err(Error::InvalidFrame),
        };
        let deadline = Instant::now() + MAX_JOB_TIME + FINAL_DELIVERY_GRACE;
        let mut last = None;
        let mut pending_cancel = None;
        loop {
            if Instant::now() >= deadline {
                return Err(Error::TimedOut);
            }
            self.owner.ensure_alive()?;
            if !pipe.readable()? {
                if !replayed
                    && let Some((id, _)) = cancel.filter(|(_, signal)| signal.is_cancelled())
                {
                    let request = self.session.request(
                        id.to_owned(),
                        0,
                        Operation::JobCancel,
                        None,
                        serde_json::json!({ "request_id": request.request_id }),
                    );
                    pipe.send(&request)?;
                    pending_cancel = Some((id, false));
                    cancel = None;
                } else {
                    thread::sleep(CONTROL_POLL);
                }
                continue;
            }
            match pipe.receive(|_| self.owner.ensure_alive())? {
                Response::Progress {
                    request_id,
                    percent,
                } if request_id == request.request_id
                    && !replayed
                    && percent < 100
                    && last.is_none_or(|prev| percent > prev) =>
                {
                    last = Some(percent);
                    on_progress(percent);
                }
                Response::Final {
                    request_id,
                    outcome,
                } if request_id == request.request_id => {
                    // The target's authenticated final is authoritative even if its late cancel
                    // was not serviced. Retire the pipe so orphaned receipts cannot be read by
                    // the next exchange, and do not wait for one at the expense of the final.
                    return Ok(if pending_cancel.is_some() {
                        Exchange::Retire(outcome)
                    } else {
                        Exchange::Reusable(Ok(outcome))
                    });
                }
                Response::Ack {
                    request_id,
                    acknowledgement,
                } if pending_cancel == Some((request_id.as_str(), false)) => {
                    pending_cancel = match acknowledgement {
                        Acknowledgement::Accepted { .. } => {
                            pending_cancel.map(|(id, _)| (id, true))
                        }
                        Acknowledgement::Rejected { .. } => None,
                    };
                }
                Response::Final {
                    request_id,
                    outcome:
                        Outcome::Succeeded {
                            revision: None,
                            result: Value::Null,
                        },
                } if pending_cancel == Some((request_id.as_str(), true)) => {
                    pending_cancel = None;
                }
                _ => return Err(Error::InvalidFrame),
            }
        }
    }
}

pub(crate) fn validate_namespace(application: &str) -> Result<(), Error> {
    if application.is_empty()
        || application.len() > 40
        || !application
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(Error::InvalidNamespace);
    }
    Ok(())
}

fn reject(pipe: &mut Pipe, request_id: &str, reason: Rejection) -> Result<(), Error> {
    pipe.send(&Reply::Ack {
        request_id,
        acknowledgement: Acknowledgement::Rejected { reason },
    })
}

fn accepted(pipe: &mut Pipe, request_id: &str, replayed: bool) -> Result<(), Error> {
    pipe.send(&Reply::Ack {
        request_id,
        acknowledgement: Acknowledgement::Accepted { replayed },
    })
}

#[derive(serde::Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Reply<'a> {
    Ack {
        request_id: &'a str,
        acknowledgement: Acknowledgement,
    },
    Progress {
        request_id: &'a str,
        percent: u8,
    },
    Final {
        request_id: &'a str,
        outcome: &'a Outcome,
    },
}

fn encode_outcome(
    buffer: &mut Vec<u8>,
    request_id: &str,
    outcome: &Outcome,
    limit: usize,
) -> Result<(), Error> {
    if let Outcome::Succeeded { result, .. } = outcome
        && !bounded_value_depth(result, crate::MAX_JSON_DEPTH - 2)
    {
        return Err(Error::Nesting);
    }
    encode_frame_limited(
        &Reply::Final {
            request_id,
            outcome,
        },
        buffer,
        limit,
    )
}

fn bounded_value_depth(value: &Value, remaining: usize) -> bool {
    match value {
        Value::Object(items) => {
            remaining != 0
                && items
                    .values()
                    .all(|item| bounded_value_depth(item, remaining - 1))
        }
        Value::Array(items) => {
            remaining != 0
                && items
                    .iter()
                    .all(|item| bounded_value_depth(item, remaining - 1))
        }
        _ => true,
    }
}

struct HashWriter(Sha256);

impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn fingerprint(envelope: &Envelope) -> Result<[u8; 32], Error> {
    let mut hashing = HashWriter(Sha256::new());
    // Exclude only the session ID (which changes on reconnect) and the request ID (journal key).
    // serde_json's default object ordering canonicalizes object key order.
    serde_json::to_writer(
        &mut hashing,
        &(
            envelope.protocol_version,
            envelope.generation,
            &envelope.operation,
            envelope.expected_revision,
            &envelope.payload,
        ),
    )
    .map_err(Error::Json)?;
    Ok(hashing.0.finalize().into())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;

    use super::*;

    struct Policy {
        cancel_allowed: AtomicBool,
    }

    impl Handler for Policy {
        fn authorize(
            &self,
            _: &PeerIdentity,
            operation: Operation,
            _: &Value,
        ) -> Result<(), Rejection> {
            match operation {
                Operation::DisplaysList => Ok(()),
                Operation::JobCancel if self.cancel_allowed.load(Ordering::Acquire) => Ok(()),
                _ => Err(Rejection::Unauthorized),
            }
        }

        fn resolve_scope(
            &self,
            operation: Operation,
            _: &Value,
        ) -> Result<AuthorizedScope, Rejection> {
            assert_eq!(operation, Operation::DisplaysList);
            Ok(AuthorizedScope {
                generation: 0,
                revision: None,
            })
        }

        fn execute(&self, operation: Operation, _: &Envelope, job: &JobContext) -> Outcome {
            assert_eq!(operation, Operation::DisplaysList);
            job.report_progress(0).unwrap();
            let limit = Instant::now() + Duration::from_secs(15);
            loop {
                if let Err(reason) = job.checkpoint() {
                    return Outcome::Failed { reason };
                }
                if Instant::now() >= limit {
                    return Outcome::Failed {
                        reason: Failure::OperationFailed,
                    };
                }
                thread::sleep(CONTROL_POLL);
            }
        }
    }

    fn read_reply(pipe: &mut Pipe, owner: &ControllerProcess) -> Response {
        pipe.receive(|_| owner.ensure_alive()).unwrap()
    }

    fn denied(pipe: &mut Pipe, owner: &ControllerProcess, envelope: &Envelope, reason: Rejection) {
        pipe.send(envelope).unwrap();
        assert_eq!(
            read_reply(pipe, owner),
            Response::Ack {
                request_id: envelope.request_id.clone(),
                acknowledgement: Acknowledgement::Rejected { reason },
            }
        );
    }

    #[test]
    fn in_flight_controls_require_current_authority_session_and_target() {
        let pid = std::process::id();
        let namespace = format!("ascii-ipc-live-auth-{pid}");
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        let policy = Policy {
            cancel_allowed: AtomicBool::new(false),
        };
        let rendezvous = controller.rendezvous().unwrap();
        let owner = rendezvous.owner();
        thread::scope(|scope| {
            let handler = &policy;
            let server = scope.spawn(move || {
                let mut conn = controller.accept().unwrap();
                conn.serve_next(handler).unwrap();
                assert!(conn.serve_next(handler).is_err());
            });
            let mut client = Client::connect(&rendezvous).unwrap();
            let mut pipe = client.pipe.take().unwrap();
            let session = client.session();
            let mut target = session.request(
                "target".into(),
                0,
                Operation::DisplaysList,
                None,
                Value::Null,
            );
            pipe.send(&target).unwrap();
            assert_eq!(
                read_reply(&mut pipe, owner),
                Response::Ack {
                    request_id: "target".into(),
                    acknowledgement: Acknowledgement::Accepted { replayed: false },
                }
            );
            assert_eq!(
                read_reply(&mut pipe, owner),
                Response::Progress {
                    request_id: "target".into(),
                    percent: 0
                }
            );
            denied(&mut pipe, owner, &target, Rejection::Busy);
            target.payload = json!(1);
            denied(&mut pipe, owner, &target, Rejection::IdempotencyConflict);

            let mut cancel = session.request(
                "cancel".into(),
                0,
                Operation::JobCancel,
                None,
                json!({"request_id":"target"}),
            );
            denied(&mut pipe, owner, &cancel, Rejection::Unauthorized);
            policy.cancel_allowed.store(true, Ordering::Release);
            cancel.session_id = "not-the-handshake-session".into();
            denied(&mut pipe, owner, &cancel, Rejection::Session);
            cancel.session_id = session.id().into();
            cancel.payload = json!({"request_id":"target","extra":true});
            denied(&mut pipe, owner, &cancel, Rejection::InvalidPayload);
            cancel.payload = json!({"request_id":"different"});
            denied(&mut pipe, owner, &cancel, Rejection::NotCancellable);
            cancel.payload = json!({"request_id":"target"});
            pipe.send(&cancel).unwrap();
            assert_eq!(
                read_reply(&mut pipe, owner),
                Response::Ack {
                    request_id: "cancel".into(),
                    acknowledgement: Acknowledgement::Accepted { replayed: false },
                }
            );
            assert_eq!(
                read_reply(&mut pipe, owner),
                Response::Final {
                    request_id: "cancel".into(),
                    outcome: Outcome::Succeeded {
                        revision: None,
                        result: Value::Null
                    },
                }
            );
            assert_eq!(
                read_reply(&mut pipe, owner),
                Response::Final {
                    request_id: "target".into(),
                    outcome: Outcome::Failed {
                        reason: Failure::Cancelled
                    },
                }
            );
            drop(pipe);
            server.join().unwrap();
        });
    }

    #[test]
    fn last_envelope_acknowledges_an_authorized_late_cancel() {
        let pid = std::process::id();
        let namespace = format!("ascii-ipc-last-control-{pid}");
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        let rendezvous = controller.rendezvous().unwrap();
        thread::scope(|scope| {
            let server = scope.spawn(move || {
                let policy = Policy {
                    cancel_allowed: AtomicBool::new(true),
                };
                let mut conn = controller.accept().unwrap();
                conn.remaining = 1;
                conn.serve_next(&policy).unwrap();
                assert!(conn.serve_next(&policy).is_err());
            });
            let mut client = Client::connect(&rendezvous).unwrap();
            let request = client.session().request(
                "late".into(),
                0,
                Operation::JobCancel,
                None,
                json!({"request_id":"finished"}),
            );
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Err(Rejection::NotCancellable)
            );
            drop(client);
            server.join().unwrap();
        });
    }

    #[test]
    fn authenticated_final_survives_a_missing_late_cancel_receipt() {
        let pid = std::process::id();
        let namespace = format!("ascii-ipc-final-race-{pid}");
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        let rendezvous = controller.rendezvous().unwrap();
        thread::scope(|scope| {
            let server = scope.spawn(move || {
                let policy = Policy {
                    cancel_allowed: AtomicBool::new(true),
                };
                let mut conn = controller.accept().unwrap();
                conn.remaining = 2;
                let job = conn.receive().unwrap();
                accepted(&mut conn.controller.pipe, &job.request_id, false).unwrap();
                // Force the original final to arrive with the cancel already written, but no
                // cancel receipt. The exhausted connection closes on client close or idle timeout.
                let cancel = conn.receive().unwrap();
                assert_eq!(cancel_target(&cancel), Ok(job.request_id.as_str()));
                assert_eq!(
                    Operation::parse(&cancel.operation),
                    Some(Operation::JobCancel)
                );
                let outcome = Outcome::Succeeded {
                    revision: None,
                    result: Value::Null,
                };
                conn.controller
                    .pipe
                    .send(&Reply::Final {
                        request_id: &job.request_id,
                        outcome: &outcome,
                    })
                    .unwrap();
                assert!(conn.serve_next(&policy).is_err());
            });
            let mut client = Client::connect(&rendezvous).unwrap();
            let request = client.session().request(
                "original".into(),
                0,
                Operation::DisplaysList,
                None,
                Value::Null,
            );
            let signal = CancellationToken::new();
            signal.cancel();
            assert_eq!(
                client
                    .execute_cancellable(&request, "late", &signal, |_| unreachable!())
                    .unwrap(),
                Ok(Outcome::Succeeded {
                    revision: None,
                    result: Value::Null
                }),
            );
            assert!(matches!(
                client.execute(&request, |_| unreachable!()),
                Err(Error::Disconnected)
            ));
            server.join().unwrap();
        });
    }
}
