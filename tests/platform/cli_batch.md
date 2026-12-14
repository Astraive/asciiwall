# CLI batch scenario EC-107 [QA-122]

Receipt index and procedure for EC-107 (P1, "Batch contains good and bad files", required
outcome "Per-item outcomes and nonzero aggregate status") in `docs/quality/edge-case-matrix.md`
("CLI and diagnostics").

## Status

EC-107 is **executed automatically** by
`ec_107_batch_with_good_and_bad_files_reports_per_item_outcomes_and_nonzero_status` in
`tests/quality/cli_diagnostics.rs` (`cargo test -p asciiwall-cli --test cli_diagnostics -- --nocapture`)
against `asciiwall batch`, following the procedure below on Windows 11 x64 (headless, CPU-only).
The receipt is `tests/evidence/qa-122/ec-107.json`. Scope is Windows plus portable crates; macOS
and Linux are deferred by user decision.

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
