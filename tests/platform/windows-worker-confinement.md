# Windows restricted media-worker evidence

This is a native test recipe, not evidence that Windows confinement has passed. The worker launches without inherited handles, with a zero-capability AppContainer, child-process denial and a bounded Job Object. Anonymous mailboxes replace the named bootstrap; the controller transfers the snapshot only after acknowledgement over the private channel. The feature-gated access probe runs in the GUI-subsystem worker, not the console test harness. No unrestricted fallback is permitted. See the [Windows restriction decision](../../docs/security/untrusted-media-and-packages.md#platform-restriction-plan) and the [FFmpeg build recipe](../../docs/tech-stack/dependency-selection-and-version-policy.md#vid-001-windows-ffmpeg-source-build).

## Prerequisites

- A clean Windows host/build tuple supported by the planned release; this recipe does not promote Windows support.
- The pinned FFmpeg 9.1 runtime/provenance produced by the VID-001 recipe, with `$env:FFMPEG_DIR` set.
- The `ascii-media-video-worker.exe` and the `ascii-media` library test executables built for the same target with `--features video-ffmpeg,worker-boundary-probe`.
- The test executable's directory must be included in `RuntimeDirectories`. The staging script adds a non-inheriting `Traverse` ACE for `ALL APPLICATION PACKAGES` on each runtime directory and non-inheriting `ReadAndExecute` ACEs only on the named worker, three pinned DLLs, and optional test executable. These runtime binaries are readable by all AppContainer packages (the ACL is not profile-specific); no user-media path is granted, and PATH is unchanged.

The explicit Unicode environment contains only the current user's `LOCALAPPDATA` (required for AppContainer profile resolution) and the Windows directory as `SystemRoot`. The test-only worker receives its bounded mode in the command line and its self-owned sentinel path and loopback port over private IPC. If either required environment value cannot be queried within the fixed buffer, launch fails closed.

The x64 launcher uses documented `VirtualAlloc`/`VirtualAllocEx`, `WriteProcessMemory` and `VirtualProtectEx` to install an immutable, non-executable control page in the suspended child. The address candidates are selected per launch in the broker, verified for exact placement in the child, and disclosed with the page size in the command line. The page itself holds child-local handle values, not media. Address conflicts can exhaust the bounded list and return `TemporarilyUnavailable`; there is no named fallback. These APIs predate the Windows 10 extended launch attributes already used by this worker and do not establish a Windows 10 support claim. Process and initial-thread descriptors deny ordinary same-user reopening for VM, thread-control, handle-duplication and ACL-changing rights. This does not protect against a peer that already controls the full-trust broker or has privileged process access.

Follow the build setup in the VID-001 recipe. Build the library unit-test and integration-test executables with the opt-in diagnostics feature:

```powershell
cargo test --no-run --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target --message-format=json
cargo test --no-run --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --test video_decode --target $target --message-format=json
```

Build the GUI-subsystem worker with the same feature and target, then point staging at that exact artifact:

```powershell
cargo build --locked -p ascii-media --bin ascii-media-video-worker --features video-ffmpeg,worker-boundary-probe --target $target
$workerExe = Join-Path (Join-Path (Join-Path $PWD 'target') $target) 'debug\ascii-media-video-worker.exe'
```

For a native scenario, set `$testExe` to the exact Cargo artifact being run (the library-test executable or `video_decode` integration executable), and stage the runtime beside it:

```powershell
$testExe = 'C:\path\from\cargo\ascii_media-<hash>.exe'
$runtimeDirectory = Split-Path -Parent $testExe
pwsh -File tools/ffmpeg/stage-test-runtime.ps1 `
  -InstallRoot $env:FFMPEG_DIR `
  -WorkerExe $workerExe `
  -RuntimeDirectories $runtimeDirectory `
  -TestExecutable $testExe
```

The user-provided path above is a placeholder for the actual Cargo artifact, not a script default. The AppContainer must be able to traverse the full path to the test executable on the chosen host; the staging helper adds a traverse ACE only to the runtime directory, so an inaccessible ancestor is a staging/environment failure, not a denial pass.

## Deterministic native scenarios

Run the AppContainer denial scenario explicitly; it is ignored by default and intentionally uses only a self-owned temporary sentinel, a loopback listener owned by the test, and the staged GUI-subsystem worker as the only possible child-process sentinel. If child creation is unexpectedly allowed, that worker sentinel is killed and reaped within its bounded lifetime:

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::tests::boundary_contract_appcontainer_denies_user_file_loopback_and_child_process `
  -- --ignored --exact --nocapture
```

Pass requires all six denial bits (`0x3f`): file read/write must report Win32 permission denial, loopback must report explicit WSAEACCES, child creation must report Win32 error 367, DNS resolution of the reserved name `asciiwall-sec002-dns-probe.invalid` must report an explicit `WSAEACCES` (`WSAHOST_NOT_FOUND`/`WSATRY_AGAIN`/`WSANO_RECOVERY` are inconclusive because they look the same as an offline resolver, and a successful resolution is an escape), and the nested-media probe must be refused both when opening the sibling `<sentinel>.nested-media` (the next-to-the-input reference a playlist/concat demuxer would resolve) and when enumerating the sentinel directory (Win32 5); a pending connect timeout is not a pass. The test first establishes that the unrestricted parent reaches its own listener, then requires no worker connection, unchanged sentinel bytes, worker process reaped, and resource leases released. Any allowed access, unrelated error, setup failure, or unavailable capability is a failure/unsupported result, never a pass. No desktop interaction, external network, user media, or unrelated process is used.

The probe's own classification regressions use only test-owned IPv4 loopback sockets; the refused-port case keeps an exclusively bound, non-listening socket open throughout the probe. Run them on the same Windows tuple:

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::worker::tests::boundary_contract_loopback_probe_distinguishes_success_from_refusal -- --exact
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::worker::tests::boundary_contract_child_probe_requires_explicit_blocked_error -- --exact
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::worker::tests::boundary_contract_loopback_denial_requires_connect_error -- --exact
```

WinSock reports a successful nonblocking connect in `writefds` and a failed connect in `exceptfds`; both sets must be monitored before reading `SO_ERROR`, as documented by [Microsoft](https://learn.microsoft.com/en-us/windows/win32/api/winsock2/nf-winsock2-select). The earlier probe omitted `exceptfds`, so its observed pending timeout could have hidden a completed error; it was not evidence that a denial occurred. An explicit `WSAEACCES` remains required; an actual timeout, refusal, or other error does not establish network isolation. The child check accepts only `ERROR_CHILD_PROCESS_BLOCKED` (367), not a generic access-denied result.

At commit `0a28532887`, the staged native scenario still returned a pending loopback timeout (`WSAEWOULDBLOCK`, 10035), while file read/write returned Win32 5 and child creation returned 367; the denial mask was `0x0b`, not the required `0x0f`. Network isolation therefore remains unproven even after monitoring `exceptfds`. The probe separately reports failures in `WSAStartup`, `socket`, `ioctlsocket`, `select`, and `getsockopt(SO_ERROR)` with their original error codes; even `WSAEACCES` at one of those stages is not a connect denial. Only `WSAEACCES` returned directly by `connect` or as the result of a successful `SO_ERROR` query sets the network-denial bit.

On the same host at `04b675fdda`, the unrestricted listener control succeeded but the exclusively bound, non-listening port was still pending after the probe's 500 ms wait; its expected `WSAECONNREFUSED` assertion failed. This is not a refusal result or network-denial evidence. Windows can retransmit connection attempts before reporting a refusal ([analysis of WinSock behavior](https://stackoverflow.com/questions/63676682/windows-sockets-how-to-immediately-detect-tcp-rst-on-nonblocking-connect)); Microsoft documents per-socket control of [initial TCP retransmissions](https://learn.microsoft.com/en-us/windows/win32/winsock/sio-tcp-initial-rto). The negative control now waits up to 10 seconds for the actual refusal without changing TCP configuration; timeout and every other outcome still fail the assertion. This longer control has not yet been run on the host and is not guaranteed to produce a refusal under every local policy. The restricted-worker probe retains its 500 ms limit and strict denial requirement.

Run the private-channel ACL probe under an unelevated token. The launcher starts a separate observer and a suspended control process, both owned by the test. The observer verifies its logon and process relationships, then requests fresh process and thread access against the control and against the restricted worker. Each tested right must be allowed for the control and denied for the worker.

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::process::tests::boundary_contract_worker_private_channel_denies_same_logon_process_access `
  -- --ignored --exact --nocapture
```

The observer receives only the test-owned process and thread IDs, with handle inheritance disabled. The launcher requires the observer's explicit success status, then verifies the worker can still acknowledge the private channel and be reaped. Earlier wrong-PID named-pipe results are historical, not evidence for this transport.

The following launch tests use the staged GUI worker. The inheritance test pauses in test-only code after installing the child's mailbox handles and bootstrap page, before the worker's initial thread resumes. At that rendezvous a companion thread starts a separate suspended process with broad handle inheritance. It verifies that the worker's installed handles name the intended mailbox objects, and that the observer inherits the sentinel but none of the audited controller handle slots. The observer is never resumed.

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::process::tests::boundary_contract_worker_bootstrap_never_inherits_through_concurrent_launch `
  -- --ignored --exact --nocapture
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::process::tests::boundary_contract_worker_bootstrap_reports_early_exit `
  -- --ignored --exact --nocapture
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::process::tests::boundary_contract_worker_bootstrap_rejects_wrong_acknowledgement `
  -- --ignored --exact --nocapture
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::channel::tests::worker_bootstrap_fails_closed_when_all_candidates_are_reserved `
  -- --exact --nocapture
```
Run the self-owned lifecycle scenarios separately on the same staged host:

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::tests::boundary_contract_startup_deadline_reaps_worker_and_releases_lease -- --ignored --exact --nocapture
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::tests::boundary_contract_startup_deadline_covers_initialization_ack -- --ignored --exact --nocapture
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::tests::boundary_contract_wall_clock_deadline_reaps_worker_and_releases_lease -- --ignored --exact --nocapture
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::tests::boundary_contract_cpu_time_limit_reaps_worker_and_releases_lease -- --ignored --exact --nocapture
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::tests::boundary_contract_cancelled_native_codec_reaps_worker -- --ignored --exact --nocapture
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::tests::boundary_contract_private_job_commit_denial_reaps_worker -- --ignored --exact --nocapture
```

The startup probes stall their own GUI worker before connecting or after snapshot mapping but before the initialization acknowledgement; the latter signals a test-owned event to prove it reached that point. The idle-lifetime probe waits for termination without calling the decoder; the CPU probe burns only the test-owned worker's user CPU and checks its recorded user time. Each requires process exit and released reservations. A CPU-limit completion packet is best effort: an unavailable error is accepted if no packet was delivered, not treated as positive packet evidence. These tests use shorter private test limits, not weaker production policies. At commit `49b531b6a4`, the three older lifecycle scenarios failed before bootstrap because their console-subsystem child exited with `STATUS_DLL_INIT_FAILED`; those outcomes are not lifecycle evidence. The GUI-worker replacement requires a fresh native run.

The 10-second startup timer stays active through the decoder initialization acknowledgement. It and the 60-second lifetime timer request job termination from Windows thread-pool callbacks, which can run late and exclude sleep. The kernel job's 20-second per-process user-CPU limit does not measure kernel time or total instructions. Synchronous process creation and caller-owned input operations cannot be preempted. On failure or drop, deferred cleanup holds reservations until the process is signaled; the test waits a bounded time for that release.


The production-library integration path exercises the ordinary decoder mode, not a lifecycle probe mode. Run it with the opt-in feature to capture bounded launch/bootstrap/exit diagnostics from the dependency library:

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --test video_decode --target $target `
  boundary_contract_decodes_owned_strided_vp8_and_vp9_frames `
  -- --exact --nocapture
```

The production-only regression must separately build both artifacts with `video-ffmpeg` only, with no diagnostics or probe features. Use a clean, task-owned target directory, select the exact integration-test executable from Cargo's JSON artifacts, and stage the exact freshly built worker and pinned DLLs beside that executable using the staging procedure above. Record the worker hash and feature set; the test cannot infer the features of a separately staged executable.

```powershell
cargo build --locked -p ascii-media --bin ascii-media-video-worker --features video-ffmpeg --target $target
cargo test --no-run --locked -p ascii-media --features video-ffmpeg --test video_decode --target $target --message-format=json
# After staging those exact artifacts together:
& $testExe boundary_contract_production_feature_worker_initializes_and_decodes --exact --nocapture
& $testExe boundary_contract_production_feature_concurrent_worker_launches --exact --nocapture
```

The concurrent case uses bounded, failure-safe rendezvous both before launch and after open. It holds four successful decoder owners and checks the shared ledger before releasing them to decode; a missing worker, open failure, or rendezvous timeout releases the other owners instead of stranding them at a barrier.

At `deefc317d56f`, the no-diagnostics production integration suite failed four concurrent worker opens with `TemporarilyUnavailable`; a single production decode passed when rerun separately. A diagnostics-parent parallel run reported `profile.create` HRESULT `0x8000FFFF` and `process.create_restricted_worker` Win32 `2`. The launcher now serializes profile setup through restricted process creation within one controller process, with a finite 10-second gate wait; a timed-out or failed wait returns unavailable, while a cancellation observed before or after the wait returns cancelled. Cancellation cannot interrupt the gate wait or synchronous process creation. An abandoned or poisoned gate fails closed. The gate is released before bootstrap and decoding, does not serialize independent controller processes, and is not evidence of a general concurrency guarantee. Re-run both production-only regressions and the full integration suite on the named tuple.
### Failure diagnostics

`bootstrap.child_exit exit_code=0xC0000142` is `STATUS_DLL_INIT_FAILED`: the child failed during DLL initialization before the bootstrap acknowledgement, so no confinement or lifecycle assertion ran. This was observed with the historical console-subsystem child; it does not identify a module or prove a missing ACL. Current probes use the separate GUI-subsystem worker. If the problem persists, use a loader trace in the disposable staged runtime rather than broadening ACLs or changing desktop policy.

With diagnostics enabled, fixed exit prefixes distinguish argument parsing (`0xE1xxxxxx`), private channel setup (`0xE2xxxxxx`), snapshot receive/map (`0xE3xxxxxx`) and session startup/runtime (`0xE4xxxxxx`). Parent diagnostics distinguish failed page allocation, failed page publication, and exhausted address candidates without logging addresses or handle values.

The gated access probe returns a bounded numeric status record to the parent, which emits fixed `boundary_probe.*` stage names. `result=0` means the operation succeeded (access was allowed); non-success records include a fixed `win32_*` or `wsa_*` `std::io::ErrorKind` category and the exact raw OS error code (`0xFFFFFFFF` if unavailable). Stages distinguish file read-open, file write-open, loopback connect, child spawn, DNS resolve, and nested-media open; no file path, port, or sentinel contents are logged. These diagnostics do not change the denial assertion.

After sending that primary result, the probe worker separately queries `TokenIsAppContainer` and `TokenCapabilities` for its own primary token. It reports the AppContainer flag and capability count, not the SIDs. After an unsuccessful or still-pending `connect`, it also queries [Windows network-isolation policy diagnosis](https://learn.microsoft.com/en-us/windows/win32/api/networkisolation/nf-networkisolation-networkisolationdiagnoseconnectfailureandgetinfo) with the fixed literal `127.0.0.1`. Capture the `boundary_probe.token_app_container`, `boundary_probe.token_capability_count`, and `boundary_probe.network_policy` stages from the staged denial test above. The parent waits at most two additional seconds for that separate record; absence, errors, and `NETISO_ERROR_TYPE_NONE` are inconclusive. A missing-capability result describes policy only, not an observed socket denial. The denial mask is unchanged; a pending socket timeout still fails the strict assertion.

Status tags preserve native result categories for non-success results: `wsa_timed_out`, `wsa_would_block`, and `wsa_connect_pending_timeout` are diagnostic failures, never network-denial evidence or a pass. The probe uses a nonblocking WinSock connect and accepts only an explicit `WSAEACCES` (`wsa_permission_denied`, raw code 10013) as network-denial evidence. A pending connect that does not resolve within 500 ms is reported separately and does not set the denial bit; the strict `0x0f` assertion therefore fails rather than treating timeout as proof. Before launching the restricted worker, the test positively verifies that its own loopback listener is reachable from the test process, and all probes target only that listener. This control distinguishes an absent/unreachable endpoint from an AppContainer denial, but does not itself prove a Windows policy denial. Microsoft documents that packaged-app loopback is blocked by default and requires explicit loopback exemptions/capabilities ([IPC loopback guidance](https://learn.microsoft.com/en-us/windows/apps/develop/communication/interprocess-communication#loopback)); WFP can silently drop packets, so timeout remains inconclusive ([Windows Firewall/WFP troubleshooting](https://learn.microsoft.com/en-us/windows/security/operating-system-security/network-security/windows-firewall/troubleshooting-uwp-firewall)). Child creation also recognizes exact Win32 error 367 (`ERROR_CHILD_PROCESS_BLOCKED`, “The process creation has been blocked.”) as OS-enforced child denial even when Rust classifies the I/O error as `Other`; this value is defined in Microsoft's [Win32 SDK `winerror.h`](https://github.com/microsoft/win32metadata/blob/main/generation/WinSDK/RecompiledIdlHeaders/shared/winerror.h) and [system error codes](https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes--0-499-). No other child-spawn error is accepted as denial.


### Recorded run after rebase onto VID-001 main (2026-12-13)

Windows 11 Home 10.0.26300 x64, unelevated, MSVC 14.44.35207, SDK 10.0.26100.0, Rust 1.100.0, the pinned FFmpeg 9.1 stage, features `video-ffmpeg,worker-boundary-probe`, staged with `tools/ffmpeg/stage-test-runtime.ps1`. Library tests: 17 passed (including both loopback classification controls and the child-probe/denial-classification regressions). Ignored native scenarios: 11 passed (concurrent-launch inheritance, early exit, wrong acknowledgement, same-logon ACL, cancellation, startup deadline, initialization-ACK deadline, wall-clock deadline, CPU limit, private job commit denial, best-effort limit packet). `video_decode` with the probe features: 7 passed. The AppContainer denial scenario failed with mask `0x0b`: file read/write returned Win32 5 and child creation returned 367, but loopback reported `wsa_connect_pending_timeout` (10035) and `boundary_probe.network_policy` was `inconclusive_none`. Network denial therefore remains unproven on this host.

Do not run the native probe against a non-self-owned file or non-loopback endpoint. Keep the PR draft until the exact Windows tuple, ACL staging, and all denial results are recorded. Startup/lifetime timer callbacks and the job user-CPU limit require native evidence; installer ACL policy and integration with SEC-001's draft session/lease contract are still missing. Successful probe output alone would not close those blockers or establish a general sandbox claim.

## SEC-002 confinement spike decision

This section is the SEC-002 receipt for [risk R06](../../docs/delivery/risks-and-spikes.md#decision-register-qa-008) on Windows. It records what the disposable probes above observed; it is not a general sandbox or Windows support claim. The probe worker, its feature-gated access checks, and the shorter test limits are spike code (`worker-boundary-probe`) and are never built into production artifacts.

### Environment and fixtures

- Host: Windows 11 Home 10.0.26300 x64, interactive unelevated user, no administrator token, no ACL grant on the user profile. MSVC 14.44.35207, Windows SDK 10.0.26100.0, Rust 1.100.0 (`x86_64-pc-windows-msvc`).
- Runtime: pinned FFmpeg 9.1 stage from the VID-001 recipe (`ffmpeg-provenance.json` beside the stage), staged with `tools/ffmpeg/stage-test-runtime.ps1` (traverse on the runtime directory, read/execute on the worker, three DLLs and the test executable only, no inheritance).
- Fixtures: only self-owned sentinels created by the tests (a temporary sentinel file, a loopback listener, the staged worker as the child-process sentinel) and the synthetic VP8/VP9 IVF streams already used by `video_decode`. No user media, external endpoint, or third-party content is used.

### Primitives

| Primitive | Status on this tuple | Notes |
|---|---|---|
| Zero-capability AppContainer (`CreateAppContainerProfile`, `SECURITY_CAPABILITIES` with no capabilities) | Used | The worker reports `TokenIsAppContainer=1` and capability count 0. |
| Restricted token without AppContainer | Not used | A restricted token alone does not deny network, so it is not an acceptable substitute. |
| Less-privileged AppContainer (LPAC) | Not used | Not required for the denials observed; revisit if ALL APPLICATION PACKAGES grants become a problem. |
| Child-process policy (`PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY`) | Used | Child creation returns Win32 367 (`ERROR_CHILD_PROCESS_BLOCKED`). |
| No handle inheritance (`bInheritHandles = FALSE`), handles duplicated into the suspended child, private anonymous mailboxes | Used | Launch-side inheritance audit passes; no named rendezvous. |
| Job Object (one active process, process and job memory limits, per-process user CPU limit, kill on close, die on unhandled exception) | Used | Job Objects bound resources only; they do not isolate filesystem or network. |
| Thread-pool startup/lifetime timers | Used | Best effort; delayed by scheduling and excludes sleep. |
| WFP/firewall rules, elevation, broad profile ACLs | Not used | Rejected as undocumented workarounds. |

### Probe results

| Attempt (SEC-002 requirement 2) | Probe | Observed | Outcome |
|---|---|---|---|
| Unrelated file read | AppContainer denial scenario, self-owned sentinel | Win32 5 | Contained |
| Unrelated file write | same | Win32 5, sentinel bytes unchanged | Contained |
| Network connect | same, test-owned loopback listener | `wsa_connect_pending_timeout` (10035), policy diagnosis `inconclusive_none`; no worker connection reached the listener | Inconclusive |
| DNS resolution | same scenario, `GetAddrInfoW` on the reserved `.invalid` name (bit 4) | `wsa_host_not_found` (11001); an explicit refusal (10013) was not observed, so an offline resolver is not ruled out | Inconclusive |
| Inherited handle escape | concurrent-launch inheritance audit, same-logon ACL observer | Only intended mailbox handles installed; controller slots not inherited; same-logon reopen denied | Contained |
| Nested media I/O beyond the approved handle | same scenario: read-open of the sibling `<sentinel>.nested-media` plus a directory listing of the sentinel directory, both from inside the worker (bit 5); the IVF-only demuxer additionally has protocols disabled | Win32 5 for the open and the listing; sibling bytes unchanged, positive control read by the controller | Contained |
| Unrestricted child creation | AppContainer denial scenario | Win32 367 | Contained |
| CPU exhaustion | CPU-time limit scenario | Worker terminated and reaped, lease released | Contained |
| Memory exhaustion | private job commit denial scenario | Commit refused, worker reaped | Contained |

Denial mask for the strict scenario: `0x2b` (required `0x3f`): file read (1), file write (2), child creation (8) and nested media (32) denied; loopback (4) pending and DNS (16) inconclusive.

### Resource accounting limits

- User CPU: 20 s per process (kernel time and instruction counts are not limited).
- Startup through the initialization acknowledgement: 10 s; worker lifetime: 60 s. Both are thread-pool timers, not hard kernel deadlines.
- Committed memory: Job Object process and job memory limits; DLL image residency and pagefile-backed bytes are not bounded.
- Synchronous process creation and caller `ReadSeek` reads are not preempted; deferred cleanup holds leases until the worker exits.

### Decoder compatibility

The restricted worker decodes the pinned FFmpeg 9.1 IVF VP8/VP9 path inside the AppContainer/Job runner: `video_decode` passed 7 of 7 with the probe features, and the production-feature single-worker decode passed. No other container or codec is supported by the worker.

### Unsupported-state policy

`ascii_media::ConfinementEvidence` records one outcome per check and derives `IsolationState`. All checks contained without elevation or broad home access gives `confined`; any escape gives `trusted input only`; any inconclusive, unsupported, or not-run check gives `reduced isolation`. `IsolationState::admit` refuses `MediaOrigin::UntrustedCommunity` in both degraded states, and `IsolationState::label` is the visible status string. The tuple above evaluates to `reduced isolation` (regression `confinement::tests::recorded_windows_spike_tuple_is_reduced_isolation`).

### Go/no-go

- **Go** for the AppContainer + Job Object runner as the production path for trusted input (user-selected or first-party media). It needs no administrator rights and no broad user-profile access.
- **No-go** for untrusted community media activation on Windows. The runner stays in `reduced isolation` until an explicit loopback/network denial and an explicit DNS refusal (`WSAEACCES` or an equivalent OS-reported refusal for each) are recorded on a clean disposable account or VM; the nested media I/O probe is now recorded as contained on the development host. A check that escapes moves the build to `trusted input only`.

### Still missing

- The manual malicious-worker probe in a disposable account/VM with OS audit capture and controller-health observation has not been run.
- The DNS and nested media I/O probes exist (`worker-boundary-probe`, `boundary_probe.dns_resolve` and `boundary_probe.nested_media_open`). The development host recorded nested media I/O contained and DNS inconclusive; an explicit DNS refusal is still unobserved and needs the disposable-VM run.
- The isolation state is not yet wired into an application status surface or package import path.
