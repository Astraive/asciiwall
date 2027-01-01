//! Desktop control client (CLI-003): apply/pause/resume/stop/status/displays/refresh/quit.
//!
//! The CLI is a client of the same-user controller over the authenticated local IPC protocol
//! owned by `ascii-ipc`; it never listens, never starts a controller on its own, and never
//! opens a TCP port. A [`ControllerLocator`] supplies an already authenticated session; on
//! Windows the production locator discovers the running desktop controller through the
//! `ascii-ipc` discovery authority (SEC-001). This module adds what the command line owns on top
//! of the transport:
//!
//! * explicit targets: a mutation names one display or `--all-displays`, never an implicit one;
//! * revisions: every mutation is sent with the revision it was decided against, so a
//!   concurrent UI/CLI edit is reported as a conflict (exit 12) with the current revision and is
//!   never overwritten;
//! * one request ID per commit, reused only when the caller repeats a request on purpose, so
//!   the controller's deduplication prevents a second commit;
//! * Ctrl+C: the process cancellation token is handed to the transport, which sends one
//!   authenticated `job.cancel` and waits a bounded time for the original job's final outcome;
//! * failure discrimination: an absent endpoint, a stale endpoint whose controller process has
//!   exited, an unauthorized peer and an incompatible protocol are separate exit-9 codes, and a
//!   dropped connection during a mutation is reported, never silently retried.

use ascii_core::CancellationToken;
use ascii_ipc::commands::Recovery;
use ascii_ipc::{Envelope, Operation, Outcome, Rejection};
use ascii_runtime::refresh::RefreshScope;
use serde_json::{Value, json};

use crate::diagnostic::CliError;
use crate::package::Report;

/// Bound on displays one `--all-displays` command may touch.
const MAX_TARGETS: usize = 16;
const MAX_ID_BYTES: usize = 64;

/// What the transport reports when it cannot give a usable session or answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlError {
    /// No controller endpoint is available.
    Absent,
    /// An endpoint exists but its controller process has exited. It is never adopted or
    /// repaired from here, and no process is signalled.
    Stale,
    /// The peer is not the authenticated same-user/session controller.
    Unauthorized,
    /// The controller speaks an incompatible protocol major version.
    Incompatible,
    /// The connection dropped before a final outcome arrived.
    Disconnected,
    /// The job deadline elapsed before a final outcome arrived.
    TimedOut,
    /// Malformed or unexpected frame.
    Protocol,
}

/// One authenticated, version-negotiated controller session.
pub trait ControlSession {
    /// Builds a canonical envelope under this session's negotiated protocol and session ID.
    fn request(
        &self,
        request_id: String,
        generation: u64,
        operation: Operation,
        expected_revision: Option<u64>,
        payload: Value,
    ) -> Envelope;

    /// Runs one request. While it waits, a signalled `signal` sends one authenticated
    /// `job.cancel` under `cancel_id`; the original job's final outcome is still what returns.
    fn execute(
        &mut self,
        request: &Envelope,
        cancel_id: &str,
        signal: &CancellationToken,
        on_progress: &mut dyn FnMut(u8),
    ) -> Result<Result<Outcome, Rejection>, ControlError>;
}

/// Finds and connects to the running controller. Negotiation happens in `connect`, before any
/// request carries data.
pub trait ControllerLocator {
    fn connect(&self) -> Result<Box<dyn ControlSession + '_>, ControlError>;
}

/// A locator that never finds a controller: the locator on platforms without a controller
/// transport (macOS/Linux are deferred). Every command reports an unavailable controller instead
/// of guessing a PID or endpoint.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoControllerLocator;

impl ControllerLocator for NoControllerLocator {
    fn connect(&self) -> Result<Box<dyn ControlSession + '_>, ControlError> {
        Err(ControlError::Absent)
    }
}

#[cfg(windows)]
mod windows {
    use std::sync::OnceLock;

    use ascii_core::CancellationToken;
    use ascii_ipc::{
        Client, ControllerRendezvous, Envelope, Error, Operation, Outcome, Rejection,
        TrustedController,
    };
    use serde_json::Value;

    use super::{ControlError, ControlSession, ControllerLocator};

    const CONNECT_BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

    /// Controller namespace of the AsciiWall desktop application.
    pub const DESKTOP_APPLICATION: &str = "desktop";
    /// The always-on daemon executable shipped next to the CLI (APP-001).
    pub const DESKTOP_IMAGE: &str = "asciiwall-daemon.exe";

    /// A locator over a process-pinned rendezvous from a trusted launcher.
    pub struct RendezvousLocator<'a>(pub &'a ControllerRendezvous);

    /// The production locator: finds the running controller of this user, logon and integrity
    /// level through the `ascii-ipc` discovery authority. The controller process is pinned and
    /// its token principal and executable image are checked before anything is written; a name,
    /// file or PID is never trusted. Discovery runs once per locator; later connections reuse the
    /// pinned process, so a controller that exits in between is reported stale, not replaced.
    pub struct DiscoveryLocator {
        application: String,
        trusted: Option<TrustedController>,
        pinned: OnceLock<ControllerRendezvous>,
    }

    impl DiscoveryLocator {
        /// The desktop controller `asciiwall-daemon.exe` installed next to this CLI. Without
        /// that executable no controller can be trusted, and every command reports it absent.
        #[must_use]
        pub fn desktop() -> Self {
            Self {
                application: DESKTOP_APPLICATION.into(),
                trusted: TrustedController::sibling(DESKTOP_IMAGE).ok(),
                pinned: OnceLock::new(),
            }
        }

        /// A controller of `application` running the `trusted` executable.
        #[must_use]
        pub fn new(application: &str, trusted: TrustedController) -> Self {
            Self {
                application: application.into(),
                trusted: Some(trusted),
                pinned: OnceLock::new(),
            }
        }

        fn rendezvous(&self) -> Result<&ControllerRendezvous, ControlError> {
            if let Some(pinned) = self.pinned.get() {
                return Ok(pinned);
            }
            let trusted = self.trusted.as_ref().ok_or(ControlError::Absent)?;
            let discovered = ControllerRendezvous::discover(&self.application, trusted)
                .map_err(|error| map(&error, true))?;
            // A concurrent discovery on another thread may have won; either pin is equivalent.
            Ok(self.pinned.get_or_init(|| discovered))
        }
    }

    impl ControllerLocator for DiscoveryLocator {
        fn connect(&self) -> Result<Box<dyn ControlSession + '_>, ControlError> {
            RendezvousLocator(self.rendezvous()?).connect_session()
        }
    }

    struct ClientSession<'a>(Client<'a>);

    fn map(error: &Error, connecting: bool) -> ControlError {
        match error {
            Error::UnauthorizedPeer => ControlError::Unauthorized,
            Error::IncompatibleVersion => ControlError::Incompatible,
            // The pinned controller process has exited.
            Error::Disconnected if connecting => ControlError::Stale,
            Error::Io(_) if connecting => ControlError::Absent,
            Error::Disconnected => ControlError::Disconnected,
            Error::TimedOut => ControlError::TimedOut,
            _ => ControlError::Protocol,
        }
    }

    impl<'a> RendezvousLocator<'a> {
        fn connect_session(&self) -> Result<Box<dyn ControlSession + 'a>, ControlError> {
            // A busy or closing pipe means the controller owner has not yet re-armed its single
            // listening instance. Nothing has been sent at that point, so waiting briefly is safe.
            Client::connect_within(self.0, CONNECT_BUSY_WAIT)
                .map(|client| Box::new(ClientSession(client)) as Box<dyn ControlSession + 'a>)
                .map_err(|error| map(&error, true))
        }
    }

    impl ControllerLocator for RendezvousLocator<'_> {
        fn connect(&self) -> Result<Box<dyn ControlSession + '_>, ControlError> {
            self.connect_session()
        }
    }

    impl ControlSession for ClientSession<'_> {
        fn request(
            &self,
            request_id: String,
            generation: u64,
            operation: Operation,
            expected_revision: Option<u64>,
            payload: Value,
        ) -> Envelope {
            self.0.session().request(
                request_id,
                generation,
                operation,
                expected_revision,
                payload,
            )
        }

        fn execute(
            &mut self,
            request: &Envelope,
            cancel_id: &str,
            signal: &CancellationToken,
            on_progress: &mut dyn FnMut(u8),
        ) -> Result<Result<Outcome, Rejection>, ControlError> {
            self.0
                .execute_cancellable(request, cancel_id, signal, on_progress)
                .map_err(|error| map(&error, false))
        }
    }
}

#[cfg(windows)]
pub use windows::{DESKTOP_APPLICATION, DESKTOP_IMAGE, DiscoveryLocator, RendezvousLocator};

/// The locator the `asciiwall` binary uses on this platform.
#[must_use]
pub fn production_locator() -> Box<dyn ControllerLocator> {
    #[cfg(windows)]
    {
        Box::new(DiscoveryLocator::desktop())
    }
    #[cfg(not(windows))]
    {
        Box::new(NoControllerLocator)
    }
}

/// Which displays a command acts on. There is no implicit default.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    Display(String),
    AllDisplays,
}

/// One desktop-control command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlCommand {
    Apply {
        package: String,
        target: Target,
    },
    Pause {
        target: Target,
    },
    Resume {
        target: Target,
    },
    Stop {
        target: Target,
    },
    Status {
        job: Option<String>,
    },
    DisplaysList,
    Refresh {
        scope: RefreshScope,
    },
    Quit,
    /// Stage a package import as a cancellable controller job with progress. This is the job
    /// shape Ctrl+C cancellation applies to; `package import` into a running controller will
    /// issue it.
    Import {
        package: String,
        units: u32,
    },
}

/// Request options shared by every command.
#[derive(Clone, Debug, Default)]
pub struct ControlOptions {
    /// Revision the caller's decision was based on. Without it a mutation uses the revision
    /// read from the controller moments earlier, so only a change in between conflicts.
    pub expected_revision: Option<u64>,
    /// Caller-chosen request ID, used to repeat a request without a second commit. Requires
    /// `expected_revision`, because the controller deduplicates on the whole request.
    pub request_id: Option<String>,
    /// `--start`: ask for a controller to be started when none is running.
    pub start: bool,
}

impl ControlCommand {
    /// Stable command name for status objects and errors.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Apply { .. } => "wallpaper.apply",
            Self::Pause { .. } => "wallpaper.pause",
            Self::Resume { .. } => "wallpaper.resume",
            Self::Stop { .. } => "wallpaper.stop",
            Self::Status { .. } => "wallpaper.status",
            Self::DisplaysList => "displays.list",
            Self::Refresh { .. } => "refresh",
            Self::Quit => "quit",
            Self::Import { .. } => "package.import",
        }
    }

    const fn operation(&self) -> Operation {
        match self {
            Self::Apply { .. } => Operation::WallpaperApply,
            Self::Pause { .. } => Operation::WallpaperPause,
            Self::Resume { .. } => Operation::WallpaperResume,
            Self::Stop { .. } => Operation::WallpaperStop,
            Self::Status { .. } => Operation::WallpaperStatus,
            Self::DisplaysList => Operation::DisplaysList,
            Self::Refresh { .. } => Operation::DesktopRefresh,
            Self::Quit => Operation::ControllerQuit,
            Self::Import { .. } => Operation::PackageImport,
        }
    }

    const fn target(&self) -> Option<&Target> {
        match self {
            Self::Apply { target, .. }
            | Self::Pause { target }
            | Self::Resume { target }
            | Self::Stop { target } => Some(target),
            _ => None,
        }
    }

    /// Mutations change assignments and are revision-scoped. Refresh and quit are controls:
    /// they check a revision only when the caller supplied one.
    const fn mutates(&self) -> bool {
        self.target().is_some() || matches!(self, Self::Import { .. })
    }

    const fn assignment_scoped(&self) -> bool {
        matches!(
            self,
            Self::Pause { .. } | Self::Resume { .. } | Self::Stop { .. }
        )
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn error(exit: u8, code: &'static str, category: &'static str, message: String) -> CliError {
    CliError::dynamic(exit, code, category, message)
}

fn with_result(mut error: CliError, result: Value) -> CliError {
    error.result = Some(result);
    error
}

/// Exit 9 for every way the controller cannot be reached or spoken to.
fn connect_error(failure: ControlError) -> CliError {
    let (code, message) = match failure {
        ControlError::Absent => (
            "control.controller-unavailable",
            "no AsciiWall desktop controller is running for this user and session: start AsciiWall Desktop first; the CLI never spawns one implicitly",
        ),
        ControlError::Stale => (
            "control.stale-endpoint",
            "the controller endpoint is stale because its process has exited; nothing was sent and no process was signalled",
        ),
        ControlError::Unauthorized => (
            "control.unauthorized-peer",
            "the endpoint is not an authenticated same-user controller; nothing was sent",
        ),
        ControlError::Incompatible => (
            "control.protocol-mismatch",
            "the controller speaks an incompatible protocol version; nothing was sent",
        ),
        ControlError::Disconnected | ControlError::TimedOut | ControlError::Protocol => (
            "control.protocol-failure",
            "the controller did not complete the connection handshake",
        ),
    };
    error(9, code, "controller", message.into())
}

fn rejection_error(rejection: Rejection, request_id: &str, expected: Option<u64>) -> CliError {
    let result = json!({ "request_id": request_id, "expected_revision": expected });
    match rejection {
        Rejection::RevisionConflict { current_revision } => with_result(
            error(
                12,
                "control.revision-conflict",
                "conflict",
                format!(
                    "the desktop state changed: controller revision is {current_revision}, expected {}; nothing was changed. Re-read it with `wallpaper status` and decide again",
                    expected.map_or_else(|| "none".into(), |value| value.to_string())
                ),
            ),
            json!({
                "request_id": request_id,
                "expected_revision": expected,
                "current_revision": current_revision,
            }),
        ),
        Rejection::StaleGeneration => with_result(
            error(
                12,
                "control.stale-generation",
                "conflict",
                "the assignment was replaced or removed since it was read; nothing was changed"
                    .into(),
            ),
            result,
        ),
        Rejection::IdempotencyConflict => with_result(
            error(
                12,
                "control.idempotency-conflict",
                "conflict",
                "this request ID was already used for a different request; nothing was changed"
                    .into(),
            ),
            result,
        ),
        Rejection::Unauthorized => with_result(
            error(
                5,
                "control.permission-denied",
                "permission",
                "the controller did not authorize this operation for this client".into(),
            ),
            result,
        ),
        Rejection::Version | Rejection::Session => with_result(
            error(
                9,
                "control.protocol-failure",
                "controller",
                "the controller rejected the protocol version or session".into(),
            ),
            result,
        ),
        Rejection::Busy => with_result(
            error(
                9,
                "control.busy",
                "controller",
                "the controller is busy with another job; repeat the same request later".into(),
            ),
            result,
        ),
        Rejection::InvalidPayload | Rejection::NotCancellable => with_result(
            error(
                3,
                "control.invalid-request",
                "validation",
                "the controller rejected the request as invalid (unknown display, package that was not imported, or malformed field)".into(),
            ),
            result,
        ),
    }
}

/// A transport failure after a request was sent: the outcome is unknown. Report it and the safe
/// next step; never resend automatically.
fn transport_error(
    failure: ControlError,
    operation: Operation,
    request_id: &str,
    expected: Option<u64>,
    cancelled: bool,
) -> CliError {
    let recovery = match Recovery::after_transport_error(operation) {
        Recovery::Done => "the request only reads state; run it again",
        _ => {
            "the outcome is unknown: run `wallpaper status` to read authoritative state, or repeat the identical request with the same --request-id and --expected-revision so the controller replays the recorded outcome instead of committing twice"
        }
    };
    let result = json!({
        "request_id": request_id,
        "expected_revision": expected,
        "outcome": "unknown",
    });
    if cancelled {
        return with_result(
            CliError::cancelled(
                "cancelled; the controller's final state for this request is unknown, read it with `wallpaper status`",
            ),
            result,
        );
    }
    let (code, what) = match failure {
        ControlError::TimedOut => ("control.timed-out", "the controller did not answer in time"),
        ControlError::Disconnected => (
            "control.disconnected",
            "the controller connection dropped before the final outcome",
        ),
        _ => (
            "control.protocol-failure",
            "the controller sent an unexpected frame",
        ),
    };
    with_result(
        error(9, code, "controller", format!("{what}; {recovery}")),
        result,
    )
}

struct Run<'a, 'b> {
    session: &'a mut (dyn ControlSession + 'b),
    cancellation: &'a CancellationToken,
    progress: &'a mut dyn FnMut(u8),
    counter: u32,
    base: String,
}

impl Run<'_, '_> {
    fn next_id(&mut self, label: &str) -> String {
        self.counter += 1;
        format!("{}.{label}{}", self.base, self.counter)
    }

    /// Sends one request and returns its definite outcome, or a classified error.
    fn send(
        &mut self,
        request_id: &str,
        generation: u64,
        operation: Operation,
        expected: Option<u64>,
        payload: Value,
    ) -> Result<(Option<u64>, Value), CliError> {
        if self.cancellation.is_cancelled() {
            return Err(CliError::cancelled(
                "cancelled before the request was sent; nothing was changed",
            ));
        }
        let envelope = self.session.request(
            request_id.to_owned(),
            generation,
            operation,
            expected,
            payload,
        );
        let cancel_id = format!("{request_id}.cancel");
        let result = self
            .session
            .execute(&envelope, &cancel_id, self.cancellation, self.progress)
            .map_err(|failure| {
                transport_error(
                    failure,
                    operation,
                    request_id,
                    expected,
                    self.cancellation.is_cancelled(),
                )
            })?;
        match result {
            Err(rejection) => Err(rejection_error(rejection, request_id, expected)),
            Ok(Outcome::Succeeded { revision, result }) => Ok((revision, result)),
            Ok(Outcome::SucceededWithoutResult { revision }) => Ok((
                revision,
                json!({ "request_id": request_id, "result": "committed; result omitted for size" }),
            )),
            Ok(Outcome::Indeterminate) => Err(with_result(
                error(
                    9,
                    "control.indeterminate",
                    "controller",
                    "publication may have taken effect: read `wallpaper status` before deciding; do not retry under a different request ID".into(),
                ),
                json!({ "request_id": request_id, "outcome": "indeterminate" }),
            )),
            Ok(Outcome::Failed { reason }) => Err(self.failed(reason, request_id, operation, expected)),
        }
    }

    fn failed(
        &mut self,
        reason: ascii_ipc::Failure,
        request_id: &str,
        operation: Operation,
        expected: Option<u64>,
    ) -> CliError {
        use ascii_ipc::Failure;
        let result = json!({ "request_id": request_id, "expected_revision": expected });
        match reason {
            Failure::Cancelled => with_result(
                CliError::cancelled(
                    "cancelled; the controller completed cleanup and committed nothing",
                ),
                result,
            ),
            Failure::OperationFailed if expected.is_some() => {
                // A concurrent edit may have won between admission and commit: report the
                // authoritative revision as a conflict rather than a vague failure.
                let probe = self.next_id("probe");
                match self.send(&probe, 0, Operation::WallpaperStatus, None, Value::Null) {
                    Ok((Some(current), _)) if Some(current) != expected => rejection_error(
                        Rejection::RevisionConflict {
                            current_revision: current,
                        },
                        request_id,
                        expected,
                    ),
                    _ => with_result(
                        error(
                            9,
                            "control.operation-failed",
                            "controller",
                            "the controller could not complete the operation; nothing was committed".into(),
                        ),
                        result,
                    ),
                }
            }
            Failure::Disconnected | Failure::TimedOut => transport_error(
                if reason == Failure::TimedOut {
                    ControlError::TimedOut
                } else {
                    ControlError::Disconnected
                },
                operation,
                request_id,
                expected,
                false,
            ),
            Failure::OperationFailed | Failure::ResultTooLarge => with_result(
                error(
                    9,
                    "control.operation-failed",
                    "controller",
                    "the controller could not complete the operation".into(),
                ),
                result,
            ),
            Failure::Unsupported => with_result(
                error(
                    9,
                    "control.unsupported",
                    "controller",
                    "the controller has nothing to act on (for example, no playlist is active)"
                        .into(),
                ),
                result,
            ),
            Failure::RateLimited => with_result(
                error(
                    9,
                    "control.rate-limited",
                    "controller",
                    "too many requests; retry in a second".into(),
                ),
                result,
            ),
        }
    }

    fn read(
        &mut self,
        operation: Operation,
        payload: Value,
    ) -> Result<(Option<u64>, Value), CliError> {
        let id = self.next_id("read");
        self.send(&id, 0, operation, None, payload)
    }
}

/// Reads the running controller's authoritative `wallpaper status` for `doctor`. `None` when no
/// trusted controller runs for this user and session, or it does not answer; doctor never starts
/// one and sends nothing but this read.
pub fn live_status(locator: &dyn ControllerLocator) -> Option<Value> {
    let mut session = locator.connect().ok()?;
    let request = session.request(
        format!("doctor-{}", std::process::id()),
        0,
        Operation::WallpaperStatus,
        None,
        Value::Null,
    );
    let never = CancellationToken::new();
    match session
        .execute(&request, "doctor-cancel", &never, &mut |_| {})
        .ok()?
        .ok()?
    {
        Outcome::Succeeded { result, .. } => Some(result),
        _ => None,
    }
}

/// Runs one desktop-control command against the controller `locator` provides.
///
/// `progress` receives monotonic job progress; it must not write to stdout.
pub fn run(
    command: &ControlCommand,
    options: &ControlOptions,
    locator: &dyn ControllerLocator,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(u8),
) -> Result<Report, CliError> {
    validate(command, options)?;
    if options.start {
        return Err(CliError::capability(
            "--start is not available: this build has no controller launcher, so start the AsciiWall controller first; no controller was started",
        ));
    }
    let mut session = locator.connect().map_err(connect_error)?;
    let base = options.request_id.clone().unwrap_or_else(generated_base);
    let mut run = Run {
        session: &mut *session,
        cancellation,
        progress,
        counter: 0,
        base,
    };
    match command {
        ControlCommand::Status { job } => {
            let payload = job
                .as_ref()
                .map_or(Value::Null, |job| json!({ "job": job }));
            let (_, result) = run.read(Operation::WallpaperStatus, payload)?;
            Ok(status_report(command, &result))
        }
        ControlCommand::DisplaysList => {
            let (_, result) = run.read(Operation::DisplaysList, Value::Null)?;
            Ok(displays_report(&result))
        }
        ControlCommand::Refresh { scope } => {
            let id = options
                .request_id
                .clone()
                .unwrap_or_else(|| run.next_id("refresh"));
            let (revision, result) = run.send(
                &id,
                0,
                Operation::DesktopRefresh,
                options.expected_revision,
                json!({ "scope": scope.name() }),
            )?;
            Ok(control_report(
                command,
                revision,
                result,
                "refresh accepted by the controller; it performs only this scope",
            ))
        }
        ControlCommand::Quit => {
            let id = options
                .request_id
                .clone()
                .unwrap_or_else(|| run.next_id("quit"));
            let (revision, result) = run.send(
                &id,
                0,
                Operation::ControllerQuit,
                options.expected_revision,
                json!({}),
            )?;
            Ok(control_report(
                command,
                revision,
                result,
                "controller shutdown requested",
            ))
        }
        ControlCommand::Import { package, units } => {
            let expected = match options.expected_revision {
                Some(revision) => Some(revision),
                None => run.read(Operation::WallpaperStatus, Value::Null)?.0,
            };
            let id = options
                .request_id
                .clone()
                .unwrap_or_else(|| run.next_id("import"));
            let (revision, result) = run.send(
                &id,
                0,
                Operation::PackageImport,
                expected,
                json!({ "package_id": package, "units": units }),
            )?;
            Ok(control_report(
                command,
                revision,
                result,
                "package import committed",
            ))
        }
        _ => mutate(command, options, &mut run),
    }
}

fn validate(command: &ControlCommand, options: &ControlOptions) -> Result<(), CliError> {
    if let Some(id) = &options.request_id {
        if !valid_id(id) {
            return Err(CliError::usage(
                "--request-id must be 1-64 characters of A-Z a-z 0-9 - _ .",
            ));
        }
        if matches!(command.target(), Some(Target::AllDisplays)) && id.len() > MAX_ID_BYTES - 4 {
            return Err(CliError::usage(
                "--request-id with --all-displays must be at most 60 characters",
            ));
        }
        if command.mutates() && options.expected_revision.is_none() {
            return Err(CliError::usage(
                "--request-id on a mutation requires --expected-revision, because a repeated request is only deduplicated when it is identical",
            ));
        }
    }
    if let Some(Target::Display(id)) = command.target()
        && !valid_id(id)
    {
        return Err(CliError::usage(
            "--display must be a controller display ID from `displays list`",
        ));
    }
    if let ControlCommand::Apply { package, .. } | ControlCommand::Import { package, .. } = command
        && !valid_id(package)
    {
        return Err(CliError::usage(
            "apply takes an installed package ID; import an archive first with `package import`",
        ));
    }
    if let ControlCommand::Status { job: Some(job) } = command
        && !valid_id(job)
    {
        return Err(CliError::usage("--job must be a request ID"));
    }
    Ok(())
}

fn generated_base() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!(
        "cli-{:x}-{:x}-{:x}",
        std::process::id(),
        nanos & 0xffff_ffff_ffff,
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn assignments(status: &Value) -> Vec<&Value> {
    status["assignments"]
        .as_array()
        .map(|list| list.iter().collect())
        .unwrap_or_default()
}

fn mutate(
    command: &ControlCommand,
    options: &ControlOptions,
    run: &mut Run<'_, '_>,
) -> Result<Report, CliError> {
    let target = command.target().expect("mutations have a target");
    let operation = command.operation();

    // Read only what the decision needs. A caller-supplied revision on an apply needs no read
    // at all, which also lets a repeated request reach the controller's deduplication.
    let need_status = command.assignment_scoped()
        || options.expected_revision.is_none()
        || matches!(target, Target::AllDisplays)
            && !matches!(command, ControlCommand::Apply { .. });
    let status = if need_status {
        Some(run.read(Operation::WallpaperStatus, Value::Null)?)
    } else {
        None
    };
    let mut expected = options
        .expected_revision
        .or_else(|| status.as_ref().and_then(|(revision, _)| *revision));

    let displays: Vec<String> = match target {
        Target::Display(id) => vec![id.clone()],
        Target::AllDisplays => match command {
            ControlCommand::Apply { .. } => {
                let (_, listed) = run.read(Operation::DisplaysList, Value::Null)?;
                listed["displays"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .filter_map(|value| value.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default()
            }
            _ => status
                .as_ref()
                .map(|(_, status)| {
                    assignments(status)
                        .iter()
                        .filter_map(|a| a["display_id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
        },
    };
    if displays.len() > MAX_TARGETS {
        return Err(CliError::resource(
            "the controller reported more displays than one command may act on",
        ));
    }

    let multiple = matches!(target, Target::AllDisplays);
    let mut done: Vec<Value> = Vec::new();
    let mut last_revision = expected;
    for (index, display) in displays.iter().enumerate() {
        let generation = if command.assignment_scoped() {
            let current = status.as_ref().and_then(|(_, status)| {
                assignments(status)
                    .into_iter()
                    .find(|a| a["display_id"] == display.as_str())
                    .and_then(|a| a["generation"].as_u64())
            });
            let Some(generation) = current else {
                return Err(with_result(
                    CliError::validation("no wallpaper is assigned to that display"),
                    json!({ "display_id": display, "completed": done }),
                ));
            };
            generation
        } else {
            0
        };
        let payload = match command {
            ControlCommand::Apply { package, .. } => {
                json!({ "display_id": display, "package_id": package })
            }
            ControlCommand::Pause { .. } | ControlCommand::Resume { .. } => {
                json!({ "display_id": display, "reason": "user" })
            }
            _ => json!({ "display_id": display }),
        };
        let id = match (&options.request_id, multiple) {
            (Some(base), false) => base.clone(),
            (Some(base), true) => format!("{base}.{index}"),
            (None, _) => run.next_id("m"),
        };
        match run.send(&id, generation, operation, expected, payload) {
            Ok((revision, result)) => {
                expected = revision.or(expected);
                last_revision = revision.or(last_revision);
                done.push(json!({ "request_id": id, "result": result }));
            }
            Err(mut failure) => {
                if !done.is_empty() {
                    let result = failure.result.take().unwrap_or_else(|| json!({}));
                    failure.result = Some(json!({ "failed": result, "completed": done }));
                }
                return Err(failure);
            }
        }
    }
    let human = if done.is_empty() {
        "no assigned display matched; nothing was changed\n".to_owned()
    } else {
        done.iter()
            .map(|entry| format!("{}: {}\n", command.name(), entry["result"]))
            .collect()
    };
    Ok(Report {
        command: command.name(),
        human,
        json: json!({ "revision": last_revision, "results": done }),
    })
}

fn control_report(
    command: &ControlCommand,
    revision: Option<u64>,
    result: Value,
    human: &str,
) -> Report {
    Report {
        command: command.name(),
        human: format!("{human}\n"),
        json: json!({ "revision": revision, "result": result }),
    }
}

fn status_report(command: &ControlCommand, status: &Value) -> Report {
    let mut human = String::new();
    if let Some(job) = status["job"].as_str() {
        human.push_str(&format!("job {job}: {}\n", status["status"]));
    } else {
        human.push_str(&format!("revision {}\n", status["revision"]));
        for assignment in assignments(status) {
            human.push_str(&format!(
                "{}: package {} generation {} state {} pause reasons {} host {}\n",
                assignment["display_id"].as_str().unwrap_or("?"),
                assignment["package_id"].as_str().unwrap_or("?"),
                assignment["generation"],
                assignment["effective_state"].as_str().unwrap_or("?"),
                assignment["pause_reasons"],
                assignment["host"].as_str().unwrap_or("?"),
            ));
        }
        if assignments(status).is_empty() {
            human.push_str("no wallpaper is assigned\n");
        }
    }
    Report {
        command: command.name(),
        human,
        json: status.clone(),
    }
}

fn displays_report(result: &Value) -> Report {
    let human: String = result["displays"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(|id| format!("{id}\n"))
                .collect()
        })
        .unwrap_or_default();
    Report {
        command: "displays.list",
        human,
        json: result.clone(),
    }
}
