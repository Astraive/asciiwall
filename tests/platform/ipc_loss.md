# Controller loss and shared-buffer validation, EC-109 and EC-110 [QA-122]

Receipt index for EC-109 (P0, "Controller dies while host continues", required outcome "Host
notices owner loss and exits/falls back") and EC-110 (P0, "Media worker sends invalid shared
buffer", required outcome "Consumer validates dimensions/extent/generation") in
`docs/quality/edge-case-matrix.md` ("CLI and diagnostics").

## Status

Both scenarios were executed on the Windows reference host (Windows 11 Home 10.0.26300 x64,
unelevated, headless test harness, no GPU used) by running the existing Windows `ascii-ipc`
process tests, which spawn real child processes, kill the controller and send malformed frames
across a real section handoff. Receipts: `tests/evidence/qa-122/ec-109.json` and
`tests/evidence/qa-122/ec-110.json`; `source_hash` is the SHA-256 of this file, `fixture_hash` is the
SHA-256 of the concatenated test source files named in `evidence_path`, `binary_hash` is the SHA-256
of the test executable that ran them.

Commands (from the repository root, `CARGO_TARGET_DIR` set to the worktree `target/`):

- EC-109: `cargo test -p ascii-ipc --test ipc_contract forced_controller_death`
  (kills a controller process; its job-owned host child must exit),
  `cargo test -p ascii-ipc --lib exclusive_namespace_elects_one_process_and_releases_on_owned_controller_death`
  (killed controller releases the election; stale route refuses connection) and
  `cargo test -p ascii-ipc --test process_composition controller_loss_detaches_orphan_hosts_after_the_grace_period`
  (portable policy: hosts detach after the grace period and return their budget).
- EC-110: `cargo test -p ascii-ipc --lib consumer_rejects_stale_generation_and_extent_before_snapshot`
  and `cargo test -p ascii-ipc --lib short_native_section_cannot_satisfy_the_expected_provisioned_extent`
  (the child consumer rejects a stale generation, an oversized extent and a short section) and
  `cargo test -p ascii-ipc --test ipc_contract slot_extent_timestamp_and_publication_are_checked`
  (in-process consumer rejects bad slot, generation, pool, offset, length, timestamp and zero
  height/dimension descriptors).

Limits of this evidence: dimension validation is shown by the in-process descriptor test, not
by a cross-process malformed-dimension run, and the host "falls back" half of
EC-109 is demonstrated as exit plus safe-frame retention in the portable composition test, not as
a rendered desktop wallpaper, because no wallpaper host exists on `main`. macOS and Linux are
deferred by user decision.
