# CLI automation and local IPC protocol

## No local HTTP server

The CLI talks to the same-user controller over Windows named pipes or Unix-domain sockets, not a TCP port. Use private per-user/session endpoint discovery and restrictive permissions. A local socket is not automatically authenticated: verify peer identity and a session handshake, and avoid endpoint replacement races.

The initial controller owns a single-instance lock. A second UI/CLI instance sends an authenticated Open or command request and exits. A stale lock is repaired only after verifying the previous owner is gone; do not kill an arbitrary PID from a text file.

The Windows library separates create-only controller election from its random pipe route. A trusted launcher must supply the route together with its pinned controller process handle; independently started CLI discovery is not implemented. Do not look up a public or user-writable PID, or use an occupied election as evidence that its claimant is an authentic controller.

## Message envelope

Canonical fields: `protocol_version`, `session_id`, `request_id`, `generation`, `operation`, optional `expected_revision` when mutating, and bounded `payload`. Generation zero is for controller-wide commands; assignment-scoped messages use the applicable generation. Responses carry matching request ID, success/error, resulting revision where relevant, and result data. Negotiation rejects incompatible major versions before sending large data.

A four-byte unsigned little-endian length prefix frames each JSON body. Control bodies are capped at 1 MiB with a bounded nesting depth; reject oversized prefixes before allocation. The session ID comes from the authenticated handshake and is not authentication by itself. Large media/cell buffers travel by approved shared-memory/handle mechanisms with explicit ownership and sizes, not base64 inside JSON. Every handle exchange is checked against the connection identity and expected generation.

```json
{
  "protocol_version": 4,
  "session_id": "opaque-handshake-session",
  "request_id": "cli-42",
  "generation": 0,
  "operation": "wallpaper.pause",
  "expected_revision": 12,
  "payload": {"display_id":"local-display-1","reason":"user"}
}
```

The display ID is illustrative and local, not a portable hardware identity. A package cannot send controller commands or choose an IPC endpoint.

## Cancellation and idempotence

Long-running jobs return a job ID and progress events. Ctrl+C requests cancellation, then exits after bounded cleanup. Repeating a request with the same request ID must not duplicate an import/apply operation inside the controller's bounded deduplication window.

In the Windows draft-4 adapter, the request ID is also the job ID. The initiating connection sends `job.cancel` with its current session, a fresh request ID, generation zero, no expected revision, and `{"request_id":"<active-job-id>"}` as the payload. The receipt and original final outcome are separate. A cancellation that lost to publication yields `not_cancellable`; the original final remains authoritative. If that final arrives with the receipt still outstanding, the client returns it and requires a reconnect. Progress is monotonic and may be coalesced, and silence is governed by an absolute job deadline rather than the per-frame I/O timeout. See the [Windows implementation boundary](../architecture/process-model-and-ipc.md#sec-001-windows-implementation-boundary) for limits and remaining launcher/CLI integration. `frame.attach` is a distinct, owned-host-only session, not a CLI operation.

The Windows crate's consumer API is `Client::execute_cancellable`: it is still synchronous, but a local watcher thread can signal its borrowed `CancellationToken` while the call waits. The client sends the fresh-ID control over the original authenticated connection. The controller owns one operation worker and no pending job queue; handlers must poll `JobContext::checkpoint` or its core cancellation token between bounded work units. This does not interrupt an uncooperative blocking call and does not claim production CLI Ctrl+C or desktop wiring.

The desktop-control client (`apps/cli/src/control.rs`) wires `wallpaper apply|pause|resume|stop|status`, `displays list`, `refresh` (`desktop.refresh`) and `quit` (`controller.quit`) to this protocol, and `Client::execute_cancellable` to the process Ctrl+C token. It needs an endpoint from a trusted launcher; the shipped CLI has none yet and exits 9. Test: `cargo test -p asciiwall-cli --test control_client`.

Headless Windows regressions for blocked-operation cancellation, authorization denial, duplicate control IDs, and commit/cancel terminal races: `cargo test --locked --offline --target x86_64-pc-windows-msvc -p ascii-ipc --test ipc_contract -- --nocapture`.

`succeeded_without_result` retains the committed revision without returning an oversized result. `indeterminate` means publication may have taken effect; read authoritative state before deciding what to do, and do not blindly retry under a different request ID.

Commands that change settings or assignments use revisions. A conflict returns the current revision and safe explanation. Do not overwrite unrelated changes as a convenience fallback.

## Script behavior

Machine-readable mode emits one result object for ordinary commands and documented newline-delimited objects for streaming jobs. Include a schema version, command, status, error code, and result. Human progress never contaminates stdout. `--quiet` does not suppress errors or change exit status.

No command executes arbitrary package hooks. A shell script may invoke the CLI explicitly, but the scene engine does not gain shell access. Scheduled use is through the user's chosen OS scheduler or the bounded local rule system, not a cloud task service.

## Failure handling

Controller disconnect cancels or reports the job's durable state; do not blindly retry non-idempotent operations. Host disconnect transitions assignments to recovery; media-worker disconnect invalidates its generation and releases buffers. Message floods are rate-limited per client and cannot block the UI thread.

## Tests

Wrong user/session, stale endpoint, malformed lengths, unknown operation, protocol mismatch, repeated request IDs, reconnect during Apply, Ctrl+C during export, and simultaneous UI/CLI edits. A diagnostic process must not be able to invoke privileged operations just because it can read a log file.
