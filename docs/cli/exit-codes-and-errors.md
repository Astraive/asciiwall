# Exit codes and structured errors

## Exit status contract

| Code | Symbol | Meaning |
|---:|---|---|
| 0 | ok | Completed successfully; warnings may still exist |
| 2 | usage | Invalid flags/arguments or incompatible output options |
| 3 | validation | Invalid config, package, scene, or unsupported format syntax |
| 4 | capability | Required feature/host/codec unavailable |
| 5 | permission | Access denied or required consent absent |
| 6 | media | Decode/encode/content error |
| 7 | graphics | GPU/surface/presentation failure |
| 8 | io | File read/write, disk-full, or path error |
| 9 | controller | Local controller/IPC unavailable or protocol failure |
| 10 | cancelled | User-requested cancellation after cleanup |
| 11 | resource-limit | Valid-looking input exceeds explicit resource budget |
| 12 | conflict | Revision or package identity conflict |
| 13 | integrity | Hash/signature/provenance validation failure |
| 14 | network | Explicit optional download failed |
| 15 | internal | Unexpected invariant failure; safe diagnostic ID supplied |

The CLI `convert` command maps usage `2`, validation `3`, capability `4`, permission `5`, media `6`, graphics `7`, I/O `8`, cancelled `10`, and resource-limit `11` results. Density and structural matching both use the shared conversion engines; structural is not an unavailable capability or a density fallback. Source-color fitting uses the shared original-color palette for either matcher. Text/ANSI conversion needs no desktop host; PNG additionally requires an available offscreen graphics adapter/device. A missing adapter/device is capability `4`; device loss, GPU readback, or renderer failures are graphics `7`; decode, conversion, PNG dimensions/resource estimates, or work exceeding configured bounds return resource-limit `11`. Existing-output conflicts take precedence over format and charset validation.

Successful JSON conversion reports the target `loss_notice`; ANSI16/ANSI256/truecolor output additionally reports the shared renderer's `terminal_appearance_notice`. That field is omitted for text and PNG. `--verbose` writes the same notices to stderr; quiet mode suppresses them.

## Batch precedence

When several items of one batch fail, the exit status is chosen deterministically and independently of observation order. Highest precedence first: usage (2), integrity/security (13), validation (3), conflict (12), resource-limit (11), permission (5), capability (4), media (6), graphics (7), I/O (8), controller (9) / network (14), internal (15). Cancellation observed before any output is committed is always `10`. Outputs committed before the failure are listed explicitly in `completed_outputs`. A partial archive is never success: it exits nonzero (I/O `8` when no more specific failure was recorded) and the original file is preserved. The reference implementation is `asciiwall_cli::error::batch_exit`.

## Machine output streams

Ordinary `--json` commands write exactly one newline-terminated JSON object to stdout (`schema_version`, `command`, `status`, and `result` or `error`) and nothing to stderr. Streaming jobs write NDJSON: one single-line object per record with `schema_version`, `type` (`progress` or `result`) and `data`; embedded newlines are escaped. Human progress goes only to stderr. `--quiet` never suppresses an error and never changes the exit code. Machine stdout never contains ANSI or other terminal controls.

## Structured result example

```json
{
  "schema_version": 1,
  "command": "package.import",
  "status": "error",
  "error": {
    "code": "package.path-traversal",
    "category": "validation",
    "message": "An archive entry is outside the permitted package path policy.",
    "field": "assets[2].path",
    "retryable": false
  }
}
```

Error strings are human-readable and may evolve/localize. Scripts depend on `code`, category, schema version, and exit code, not matching message text. Unknown error codes remain safely interpretable through the category.

## Error location and redaction

Prefer manifest field paths and package-relative asset names over full local paths. Sanitize control characters and cap embedded text. Never echo arbitrary metadata as terminal escape sequences or rich HTML. Include native error codes only in optional redacted diagnostics, without process memory or source pixels.

## Conformance matrix and evidence

`apps/cli/tests/cli_contract.rs` (`cargo test -p asciiwall-cli --test cli_contract`) runs the real executable with redirected streams for these rows and asserts exact exit code, category, one-object stdout, empty stderr in JSON mode and ANSI-free output, with and without `--quiet`:

| Area | Row | Exit |
|---|---|---:|
| usage | unknown command, `convert` without arguments | 2 |
| config | `config get` unknown key | 3 |
| package | `package inspect`/`validate` missing archive | 8 |
| desktop | `quit` without a controller | 9 |
| font/conversion input | missing font file | 8 |
| success | `cache clear` | 0 |

Categories without a deterministic binary-level fixture on every host (permission, media, graphics, cancelled, resource-limit, conflict, integrity, network, internal, download and failure injection) are covered by the frozen taxonomy table, the `CliError` constructor mapping test in `diagnostic.rs`, the batch precedence tests, and the per-command suites (`standalone_convert`, `package_commands`, `control_client`). Commands that are not implemented are not claimed here. macOS/Linux runs are deferred by user decision.

## Recovery examples

Missing source: Locate file, not automatic filesystem crawl. Missing window geometry: disable that optional effect, not request screen capture. Bad signature: stop remote installation and retain current wallpaper. GPU loss: bounded reinitialization then static/preview fallback. Disk full: preserve previous file and remove incomplete staging. Unsupported package format: inspect metadata safely or upgrade manually, not reinterpret it as v1.

## Stability

The CLI schema and error taxonomy need conformance tests and a compatibility policy before release. New error codes can be added within existing categories; changing the meaning of an existing code requires a major protocol/CLI contract change. The mapping above is enforced by the conformance tests for the commands listed in the matrix; commands outside it are not claimed.
