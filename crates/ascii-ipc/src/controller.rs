use std::collections::HashMap;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::HANDLE;

use crate::envelope::{MAX_RESULT_BYTES, encode_frame_limited, valid_request_id};
use crate::peer::{PeerIdentity, Principal, accept_session};
use crate::transport::Pipe;
use crate::{
    Acknowledgement, ClientHello, ControllerProcess, Envelope, Error, Failure, Operation, Outcome,
    PROTOCOL_VERSION, Rejection, Response, Session,
};

const MAX_PROGRESS: u8 = 16;
const MAX_REQUESTS_PER_CONNECTION: u8 = 32;
const JOURNAL_ENTRIES: usize = 256;
const REPLAY_WINDOW: Duration = Duration::from_secs(60);

/// Authoritative live scope of a new operation, resolved after permission and payload checks.
#[derive(Clone, Copy, Debug)]
pub struct AuthorizedScope {
    pub generation: u64,
    pub revision: Option<u64>,
}

/// Handler on the controller's serialized control worker. Never implement this by blocking an
/// OS callback. Operations routed to a separate actor must re-check revision/generation there
/// before committing state.
///
/// This adapter handles short requests only: execution owns the sole connection until the final
/// response and cannot service a simultaneous `job.cancel`. An application must not authorize
/// long operations without an independently owned bounded job and cancellation path.
pub trait Handler {
    /// Checks current permission for the authenticated peer and validates this payload, including
    /// when the request would only read a cached result. Must not depend on a live assignment:
    /// the operation being replayed may have retired it. Deny unsupported operations here.
    fn authorize(&mut self, peer: &PeerIdentity, operation: Operation, payload: &Value) -> Result<(), Rejection>;

    /// Resolves authoritative live state for a new request; never called during replay.
    fn resolve_scope(&mut self, operation: Operation, payload: &Value) -> Result<AuthorizedScope, Rejection>;

    fn execute(&mut self, operation: Operation, envelope: &Envelope, progress: &mut Progress<'_>) -> Outcome;
}

/// The only progress path available to a handler. Nothing is queued unboundedly.
pub struct Progress<'a> {
    pipe: &'a mut Pipe,
    request_id: &'a str,
    sent: u8,
    last: Option<u8>,
    delivery_failed: bool,
}

impl Progress<'_> {
    pub fn report(&mut self, percent: u8) -> Result<(), Error> {
        if self.delivery_failed {
            return Err(Error::Disconnected);
        }
        if self.sent == MAX_PROGRESS || percent >= 100 || self.last.is_some_and(|last| percent <= last) {
            return Err(Error::InvalidProgress);
        }
        self.sent += 1;
        self.last = Some(percent);
        let sent = self.pipe.send(&Reply::Progress { request_id: self.request_id, percent });
        self.delivery_failed = sent.is_err();
        sent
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
    journal: HashMap<String, JournalEntry>,
}

impl ControllerPipe {
    /// `application` is a stable name from trusted application code, never package metadata.
    pub fn bind(application: &str) -> Result<Self, Error> {
        validate_namespace(application)?;
        let principal = Principal::current()?;
        let pipe = Pipe::bind(&principal, application)?;
        Ok(Self { pipe, principal, journal: HashMap::new() })
    }

    /// Waits up to five seconds for a local client, then accepts only an OS-authenticated hello.
    pub fn accept(&mut self) -> Result<ServerConnection<'_>, Error> {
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
            Ok((peer, session)) => Ok(ServerConnection { controller: self, peer, session, remaining: MAX_REQUESTS_PER_CONNECTION }),
            Err(error) => {
                self.pipe.disconnect();
                Err(error)
            }
        }
    }
}

pub struct ServerConnection<'a> {
    controller: &'a mut ControllerPipe,
    peer: PeerIdentity,
    session: Session,
    remaining: u8,
}

impl ServerConnection<'_> {
    pub fn serve_next(&mut self, handler: &mut impl Handler) -> Result<(), Error> {
        if self.remaining == 0 {
            return Err(Error::Disconnected);
        }
        self.remaining -= 1;
        let result = self.serve(handler);
        if result.is_err() {
            self.remaining = 0;
        }
        result
    }

    fn serve(&mut self, handler: &mut impl Handler) -> Result<(), Error> {
        let controller = &mut *self.controller;
        let envelope: Envelope = controller.pipe.receive(|pipe| self.peer.verify_message(pipe, &controller.principal))?;
        if !valid_request_id(&envelope.request_id) {
            return Err(Error::InvalidFrame);
        }
        let id = envelope.request_id.as_str();
        if envelope.protocol_version != PROTOCOL_VERSION {
            return reject(&mut controller.pipe, id, Rejection::Version);
        }
        if envelope.session_id != self.session.id() {
            return reject(&mut controller.pipe, id, Rejection::Session);
        }
        let Some(operation) = Operation::parse(&envelope.operation) else {
            return reject(&mut controller.pipe, id, Rejection::Unauthorized);
        };
        self.peer.ensure_alive()?;
        if let Err(reason) = handler.authorize(&self.peer, operation, &envelope.payload) {
            return reject(&mut controller.pipe, id, reason);
        }
        let now = Instant::now();
        if let Some(entry) = controller.journal.get(id).filter(|entry| now.duration_since(entry.finished) < REPLAY_WINDOW) {
            if entry.digest != fingerprint(&envelope)? {
                return reject(&mut controller.pipe, id, Rejection::IdempotencyConflict);
            }
            accepted(&mut controller.pipe, id, true)?;
            return controller.pipe.send_encoded(&entry.encoded_final);
        }
        // A replay is not a new operation. Resolve live assignment state only for a new ID:
        // e.g. the original Stop may already have retired the assignment and its revision.
        let scope = match handler.resolve_scope(operation, &envelope.payload) {
            Ok(scope) => scope,
            Err(reason) => return reject(&mut controller.pipe, id, reason),
        };
        if (envelope.generation != 0) != operation.is_assignment() || envelope.generation != scope.generation {
            return reject(&mut controller.pipe, id, Rejection::StaleGeneration);
        }
        match scope.revision {
            Some(current_revision)
                if envelope.expected_revision != Some(current_revision)
                    && (operation.requires_revision() || envelope.expected_revision.is_some()) =>
            {
                return reject(&mut controller.pipe, id, Rejection::RevisionConflict { current_revision });
            }
            None if operation.requires_revision() || envelope.expected_revision.is_some() => {
                // Without an authoritative revision the request has no mutation scope to compare.
                return reject(&mut controller.pipe, id, Rejection::InvalidPayload);
            }
            _ => {}
        }
        controller.journal.retain(|_, entry| now.duration_since(entry.finished) < REPLAY_WINDOW);
        if controller.journal.len() == JOURNAL_ENTRIES {
            return reject(&mut controller.pipe, id, Rejection::Busy);
        }
        let digest = fingerprint(&envelope)?;

        self.peer.ensure_alive()?;
        accepted(&mut controller.pipe, id, false)?;
        let mut progress = Progress { pipe: &mut controller.pipe, request_id: id, sent: 0, last: None, delivery_failed: false };
        let outcome = catch_unwind(AssertUnwindSafe(|| handler.execute(operation, &envelope, &mut progress)))
            .unwrap_or(Outcome::Failed { reason: Failure::OperationFailed });
        let delivery_failed = progress.delivery_failed;
        // Store exactly the bounded wire final to avoid reserializing on send or reconnect.
        let mut encoded_final = Vec::new();
        if encode_outcome(&mut encoded_final, id, &outcome).is_err() {
            encode_outcome(&mut encoded_final, id, &Outcome::Failed { reason: Failure::ResultTooLarge })?;
        }
        let entry = controller.journal.entry(id.into()).or_insert(JournalEntry { digest, encoded_final, finished: Instant::now() });
        // Retain the outcome before sending it: a disconnect after execution must not rerun it.
        if delivery_failed {
            return Err(Error::Disconnected);
        }
        controller.pipe.send_encoded(&entry.encoded_final)
    }
}

impl Drop for ServerConnection<'_> {
    fn drop(&mut self) {
        self.controller.pipe.disconnect();
    }
}

/// Client side of an authenticated controller connection. There is at most one request in flight.
pub struct Client<'a> {
    pipe: Pipe,
    owner: &'a ControllerProcess,
    session: Session,
    usable: bool,
}

impl<'a> Client<'a> {
    pub fn connect(application: &str, owner: &'a ControllerProcess) -> Result<Self, Error> {
        validate_namespace(application)?;
        let principal = Principal::current()?;
        let mut pipe = Pipe::open(&principal, application)?;
        owner.verify(pipe.raw(), &principal)?;
        pipe.send(&ClientHello { protocol_version: PROTOCOL_VERSION })?;
        let session: Session = pipe.receive(|_| owner.ensure_alive())?;
        if session.protocol_version != PROTOCOL_VERSION || session.id().len() != 32
            || !session.id().bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(Error::InvalidFrame);
        }
        Ok(Self { pipe, owner, session, usable: true })
    }

    #[must_use]
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Runs a request and checks that the controller follows the bounded ack/progress/final sequence.
    pub fn execute(&mut self, request: &Envelope, mut on_progress: impl FnMut(u8)) -> Result<Result<Outcome, Rejection>, Error> {
        if !self.usable {
            return Err(Error::Disconnected);
        }
        if !valid_request_id(&request.request_id) {
            return Err(Error::InvalidFrame);
        }
        self.usable = false;
        self.owner.ensure_alive()?;
        self.pipe.send(request)?;
        let replayed = match self.response()? {
            Response::Ack { request_id, acknowledgement } if request_id == request.request_id => match acknowledgement {
                Acknowledgement::Accepted { replayed } => replayed,
                Acknowledgement::Rejected { reason } => {
                    self.usable = true;
                    return Ok(Err(reason));
                }
            },
            _ => return Err(Error::InvalidFrame),
        };
        let mut last = None;
        for count in 0..=MAX_PROGRESS {
            match self.response()? {
                Response::Progress { request_id, percent } if request_id == request.request_id
                    && !replayed && count < MAX_PROGRESS && percent < 100 && last.is_none_or(|prev| percent > prev) => {
                    last = Some(percent);
                    on_progress(percent);
                }
                Response::Final { request_id, outcome } if request_id == request.request_id => {
                    self.usable = true;
                    return Ok(Ok(outcome));
                }
                _ => return Err(Error::InvalidFrame),
            }
        }
        Err(Error::InvalidFrame)
    }

    fn response(&mut self) -> Result<Response, Error> {
        self.pipe.receive(|_: HANDLE| self.owner.ensure_alive())
    }
}

fn validate_namespace(application: &str) -> Result<(), Error> {
    if application.is_empty() || application.len() > 40
        || !application.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(Error::InvalidNamespace);
    }
    Ok(())
}

fn reject(pipe: &mut Pipe, request_id: &str, reason: Rejection) -> Result<(), Error> {
    pipe.send(&Reply::Ack { request_id, acknowledgement: Acknowledgement::Rejected { reason } })
}

fn accepted(pipe: &mut Pipe, request_id: &str, replayed: bool) -> Result<(), Error> {
    pipe.send(&Reply::Ack { request_id, acknowledgement: Acknowledgement::Accepted { replayed } })
}

#[derive(serde::Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Reply<'a> {
    Ack { request_id: &'a str, acknowledgement: Acknowledgement },
    Progress { request_id: &'a str, percent: u8 },
    Final { request_id: &'a str, outcome: &'a Outcome },
}

fn encode_outcome(buffer: &mut Vec<u8>, request_id: &str, outcome: &Outcome) -> Result<(), Error> {
    if let Outcome::Succeeded { result, .. } = outcome
        && !bounded_value_depth(result, crate::MAX_JSON_DEPTH - 2)
    {
        return Err(Error::Nesting);
    }
    encode_frame_limited(&Reply::Final { request_id, outcome }, buffer, MAX_RESULT_BYTES)
}

fn bounded_value_depth(value: &Value, remaining: usize) -> bool {
    match value {
        Value::Object(items) => remaining != 0
            && items.values().all(|item| bounded_value_depth(item, remaining - 1)),
        Value::Array(items) => remaining != 0
            && items.iter().all(|item| bounded_value_depth(item, remaining - 1)),
        _ => true,
    }
}

struct HashWriter(Sha256);

impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

fn fingerprint(envelope: &Envelope) -> Result<[u8; 32], Error> {
    let mut hashing = HashWriter(Sha256::new());
    // Exclude only the session ID (which changes on reconnect) and the request ID (journal key).
    // serde_json's default object ordering canonicalizes object key order.
    serde_json::to_writer(&mut hashing, &(envelope.protocol_version, envelope.generation,
        &envelope.operation, envelope.expected_revision, &envelope.payload)).map_err(Error::Json)?;
    Ok(hashing.0.finalize().into())
}
