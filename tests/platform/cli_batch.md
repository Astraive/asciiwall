# CLI batch scenario EC-107 [QA-122]

Receipt index and procedure for EC-107 (P1, "Batch contains good and bad files", required
outcome "Per-item outcomes and nonzero aggregate status") in `docs/quality/edge-case-matrix.md`
("CLI and diagnostics").

## Status

EC-107 has **not been executed**; `tests/evidence/qa-122/ec-107.json` is `not-run` and is never a
pass. The `asciiwall` CLI on `main` has no batch command (`asciiwall --help` lists none), so a
batch of good and bad files cannot be driven and no per-item outcome or aggregate status exists to
observe. `ec_107_batch_command_is_absent_and_not_claimed` in `tests/quality/cli_diagnostics.rs`
fails as soon as the help text mentions `batch`, which forces the scenario to be written then.

Single-file behaviour that a batch would aggregate is already covered by the CLI exit-code tests
(`apps/cli/tests/standalone_convert.rs`); that is implementation status, not EC-107 evidence.
Scope is Windows plus portable crates; macOS and Linux are deferred by user decision.

`source_hash` of the receipt is the SHA-256 of this file; `binary_hash` and `fixture_hash` are the
SHA-256 of empty input because no binary or fixture ran the scenario.

## Procedure `QA122-EC107`

1. Record the source tree hash, the `asciiwall` binary SHA-256 and the host (Windows 11 build).
2. Generate a synthetic set: two valid PNGs, one truncated PNG, one nonexistent path, one
   oversized-dimension PNG; record the SHA-256 of each.
3. Run the batch command over the set with a fresh output directory.
4. Pass only when: every input has its own outcome line (JSON with `--json`), good inputs produced
   outputs, bad inputs produced none and no partial file, and the process exit status is nonzero
   (the most severe item class, documented in `--help`).
5. Record with `python scripts/evidence.py record` (level `integration`, `procedure_id`
   `QA122-EC107`).
