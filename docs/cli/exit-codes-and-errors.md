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

## Recovery examples

Missing source: Locate file, not automatic filesystem crawl. Missing window geometry: disable that optional effect, not request screen capture. Bad signature: stop remote installation and retain current wallpaper. GPU loss: bounded reinitialization then static/preview fallback. Disk full: preserve previous file and remove incomplete staging. Unsupported package format: inspect metadata safely or upgrade manually, not reinterpret it as v1.

## Stability

The CLI schema and error taxonomy need conformance tests and a compatibility policy before release. New error codes can be added within existing categories; changing the meaning of an existing code requires a major protocol/CLI contract change. Exit-code mapping in this document is a proposed contract, not current executable behavior.
