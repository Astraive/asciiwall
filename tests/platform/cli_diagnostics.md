# CLI and diagnostics scenarios EC-101 to EC-105 [QA-121]

Procedure and receipt index for `docs/quality/edge-case-matrix.md` ("CLI and
diagnostics"). Evidence records follow `tests/evidence/evidence-record.schema.json`
and `docs/quality/acceptance-criteria.md` ("Evidence policy").

## Status

| ID | Level | Outcome | Receipt |
| --- | --- | --- | --- |
| EC-101 | integration (automated) | pass | `tests/evidence/qa-121/ec-101.json` |
| EC-102 | integration (automated) | pass | `tests/evidence/qa-121/ec-102.json` |
| EC-103 | native-manual | NOT RUN | `tests/evidence/qa-121/ec-103.json` |
| EC-104 | integration (automated) | pass | `tests/evidence/qa-121/ec-104.json` |
| EC-105 | integration (automated, same user) | pass | `tests/evidence/qa-121/ec-105.json` |

Automated scenarios live in `tests/quality/cli_security.rs` and run with
`cargo test -p asciiwall-cli --test cli_security -- --nocapture`; each prints one
`QA-121 receipt` line with the SHA-256 of its exact fixture bytes. The host for the
automated receipts is Windows 11 x64 with no GPU, display or elevated permission
involved (`headless-test-harness`). Scope is Windows plus portable crates; macOS and
Linux variants are deferred by user decision.

Related coverage in `ascii-ipc` that these scenarios build on (not a substitute for
EC-103): `transport::tests::oversized_prefix_is_denied_before_authentication_or_growth`,
`real_pipe_authenticates_rejects_and_deduplicates_across_reconnect`,
`trusted_controller_handle_rejects_another_live_process` (wrong process, same user) and
`a_squatter_on_a_stale_route_cannot_receive_a_hello_or_prevent_fresh_bind`.

Receipt hash fields: `source_hash` is the SHA-256 of `tests/quality/cli_security.rs`
(EC-101, 102, 104, 105) or of this file (EC-103); `binary_hash` is the SHA-256 of the
debug `asciiwall.exe` (EC-101, EC-102) or of the test executable (EC-104, EC-105), and
for EC-103 the SHA-256 of empty input; `fixture_hash` is the fixture digest printed by
the receipt line.

## Scenarios

### EC-101 (P1) Binary stdout combined with JSON
`convert <png> --output - --format png|txt --json` must exit 2 with category `usage`
and one JSON document on stdout, with no artwork bytes and nothing on stderr.

### EC-102 (P0) ANSI escapes inside metadata/name
Hostile CSI/OSC/C1/bidi sequences in an input name or option value must not reach
stdout or stderr, in both plain and `--json` modes.

### EC-103 (P0) Wrong user/session IPC peer
Procedure `QA121-EC103`. NOT RUN: needs a second Windows principal (another local
user or a separate logon session) on a named claimed-support host and a named reviewer;
neither is available to this run. Steps: start the controller (`ControllerPipe::bind`)
as user A, obtain the route, then from a process of user B (runas or a second
interactive session) attempt `Client::connect` / write a hello to the pipe. Require:
the connection is refused or disconnected before any command is processed, the
controller handles no request, and the trace shows no response data. Save a sanitized
trace with `python scripts/evidence.py sanitize-log` and record it as `native-manual`.
Same-user wrong-process rejection is covered automatically (see above) but does not
establish this scenario.

### EC-104 (P0) Message length/nesting flood
Oversize and zero length prefixes are rejected before any body is read or allocated,
and JSON nested beyond `MAX_JSON_DEPTH` is rejected before parsing. The existing
named-pipe test shows the connection is denied before authentication or growth.

### EC-105 (P0) Stale endpoint or multiple instances
A second `ControllerPipe::bind` for the same namespace and principal fails; after the
owner is dropped a fresh controller gets a new route and the stale rendezvous cannot
connect. The multi-session variant (another logon session on the same host) is part of
the EC-103 environment and is not run.
