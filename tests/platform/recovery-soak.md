# Recovery and resource-lifetime soak (QA-005)

Status: **partial**. The portable model soak has run; the native Windows desktop soak has **not run**. Nothing below
claims native GPU, monitor, shell, worker-process, suspend/resume or OS handle-count results.

Scope decision: Windows plus portable crates only; macOS and Linux runs are deferred by user decision.

## Portable model soak (executed)

Harness: `tests/soak/runtime_soak.rs`, registered as test `runtime_soak` in `crates/ascii-runtime`.
It drives `ResourceBudget` (CPU/decode/output permits, CPU and GPU byte charges, transition double-charge),
`CancelScope` generations (stale-commit rejection), recovery controls and `Storage` atomic config writes with a seeded,
reproducible fault schedule over two and four outputs with static, video and procedural scene mixes.

Fault schedule (each scheduled many times; coverage asserted by the test): Apply, Seek, Loop, OutputChange,
PermissionChange (permission-revoked invalidation), ShellRestart, WorkerCrash (worker-timeout cancel), GpuLoss (all scene
permits released and rebuilt), MonitorUnplug, DiskFull (injected failure at `TemporarySynced`), Cancellation,
ControllerDeath (application scope cancelled as controller-lost, fresh scope), SuspendResume (generation invalidation).

Checked every iteration: CPU/decode/output permits, CPU and GPU bytes and retained output states never exceed their caps;
stop/quit/relaunch controls stay reachable with no tray; user config bytes are unchanged after every interrupted write.
Checked at the end: all permits and charges return to zero; a stale-generation commit is never accepted; no series shows
sustained growth after warmup (`sustained_growth`, itself tested against a synthetic leak, step leak and bounded
oscillation). A forgotten permit is shown to be visible in the ledger.

Reproduce:

```
ASCIIWALL_SOAK_ITERATIONS=20000 ASCIIWALL_SOAK_OUT=tests/evidence/qa-005/soak-receipt.jsonl \
  cargo test -p ascii-runtime --test runtime_soak
```

Default repeat count is 3000 per output count (`ASCIIWALL_SOAK_ITERATIONS`, minimum 100). Seeds are `0x5EED0005 + outputs`.

### Recorded run

Host: Windows 11 x64, debug profile, headless (no GPU, compositor, shell or tray exercised), 2026-12-14.
Receipt with exact fault schedule (`schedule` line, indexes into the listed fault names) and sampled time series every 50
iterations: `tests/evidence/qa-005/soak-receipt.jsonl`.

| Outputs | Iterations | Duration | Stale commits rejected / accepted | Disk-full injections survived |
| ------- | ---------- | -------- | --------------------------------- | ----------------------------- |
| 2       | 20000      | 5.2 s    | 25480 / 0                         | 1529                          |
| 4       | 20000      | 3.7 s    | 46957 / 0                         | 1522                          |

This is a bounded repeat count on one machine, not a universal soak guarantee. A failing run reproduces from its seed
because the schedule and resource series are deterministic (asserted by `identical_seed_reproduces_the_fault_schedule`).

## Native Windows soak (not run)

Required environment: named Windows machine (OS build, GPU/driver, two and four physical or virtual outputs), shell and
worker binaries from a signed or recorded build. Not executed on this host; do not record a pass until it has been.

Procedure for the operator:

1. After warmup, record process handle, thread, private-bytes, GPU memory, decoder and shared-buffer counts (idle) as the
   baseline; sample at a fixed interval for the full run and store the time series.
2. Run repeated Apply, seek, loop, output change, permission change, shell restart and worker crash on static, video and
   procedural scenes for a documented duration and repetition count.
3. Force each fault on a recorded schedule: GPU reset/loss, monitor unplug, disk full on the settings volume, cancellation
   mid-Apply, controller kill, suspend/resume, with multiple outputs and in-flight transitions.
4. Verify: bounded retained states, stale-generation completions rejected, unrelated outputs still presenting, stop and
   safe mode reachable with the tray hidden or dead, originals/settings/installed packages intact after relaunch.
5. Classify any monotonic growth in handles/threads/memory between warmup end and run end as failure; attach the series and
   the exact fault schedule as the reproducer.

Results: not run.

| Criterion                                                          | Portable model | Native Windows |
| ------------------------------------------------------------------ | -------------- | -------------- |
| Repeated Apply/seek/loop/output/permission/shell/worker combos     | pass           | not run        |
| GPU loss, unplug, disk full, cancel, controller death, suspend     | pass (modeled) | not run        |
| Beginning/end handle and process counts, idle counters             | permits/bytes only | not run    |
| Stop/safe reachable without tray; originals and settings survive   | pass (modeled) | not run        |
