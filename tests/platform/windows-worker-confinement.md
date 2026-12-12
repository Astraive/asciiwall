# Windows restricted media-worker evidence

This is a native, ignored test recipe, not evidence that Windows confinement has passed. The worker launch requests an AppContainer with zero capabilities, a broker pipe ACL for the current logon SID and exact AppContainer SID, child-process denial, and the existing bounded Job Object. Parent-side peer-PID verification occurs before any shared handles or media data are sent. The feature-gated access probe runs in the GUI-subsystem worker executable, not the console test harness. No unrestricted fallback is permitted. Read [SEC-002's restriction decision](../../docs/security/untrusted-media-and-packages.md#platform-restriction-plan) and the VID-001 Windows FFmpeg build recipe in [dependency selection](../../docs/tech-stack/dependency-selection-and-version-policy.md#vid-001-windows-ffmpeg-source-build) first.

## Prerequisites

- A clean Windows host/build tuple supported by the planned release; this recipe does not promote Windows support.
- The pinned FFmpeg 9.1 runtime/provenance produced by the VID-001 recipe, with `$env:FFMPEG_DIR` set.
- The `ascii-media-video-worker.exe` and the `ascii-media` library test executables built for the same target with `--features video-ffmpeg,worker-boundary-probe`.
- The test executable's directory must be included in `RuntimeDirectories`. The staging script adds a non-inheriting `Traverse` ACE for `ALL APPLICATION PACKAGES` on each runtime directory and non-inheriting `ReadAndExecute` ACEs only on the named worker, three pinned DLLs, and optional test executable. These runtime binaries are readable by all AppContainer packages (the ACL is not profile-specific); no user-media path is granted, and PATH is unchanged.

The Unicode environment block is explicit and minimal: it contains the current user's `LOCALAPPDATA` (required for AppContainer profile resolution) and the Windows directory as `SystemRoot`; the test-only GUI worker probe receives its bounded mode in the command line and its self-owned sentinel path/loopback port through the PID-checked bootstrap pipe. No other parent variables (including `PATH`) are inherited. If either required value cannot be queried within the fixed buffer, launch fails closed.

The full-trust broker and AppContainer worker use the same unqualified host pipe name (`\\.\pipe\<nonce-name>`). The former `LOCAL\` name returned `ERROR_FILE_NOT_FOUND` from the AppContainer client; Windows documents `LOCAL\` for packaged-app pipes and full-trust cross-boundary IPC separately in [the pipe guidance](https://learn.microsoft.com/en-us/windows/apps/develop/communication/interprocess-communication#pipes). The DACL grants only the current logon SID and this worker's exact AppContainer SID—never `ALL APPLICATION PACKAGES` or `Everyone`. These ACEs are an allow union, not an intersection: a same-logon process can open the endpoint, and the nonce is visible in the worker command line. Parent-side client-PID verification rejects that peer before duplicating handles or writing snapshot/probe data, preserving bootstrap confidentiality, but a competing same-logon client can consume the single pipe instance and cause startup denial. This denial-of-service exposure remains unresolved; this pipe is not an authenticated secret channel against same-logon attackers.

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

Pass requires all four denial bits: file read/write must report Win32 permission denial, loopback must report explicit WSAEACCES, and child creation must report Win32 error 367; a pending connect timeout is not a pass. The test first establishes that the unrestricted parent reaches its own listener, then requires no worker connection, unchanged sentinel bytes, worker process reaped, and resource leases released. Any allowed access, unrelated error, setup failure, or unavailable capability is a failure/unsupported result, never a pass. No desktop interaction, external network, user media, or unrelated process is used.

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

The pipe peer-authentication scenario documents the same-logon reachability limitation and proves PID mismatch rejection before bootstrap data:

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::process::tests::boundary_contract_worker_pipe_rejects_same_logon_peer_before_bootstrap_data `
  -- --ignored --exact --nocapture
```

No test claims that the DACL denies same-logon clients; it verifies that an accepted but wrong-PID connection receives no bootstrap bytes.

The following ignored launch tests use the staged GUI worker; the inheritance test also creates a suspended, test-owned console process as an inheritance control:

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::process::tests::boundary_contract_worker_bootstrap_never_inherits_through_concurrent_launch `
  -- --ignored --exact --nocapture
cargo test --locked -p ascii-media --features video-ffmpeg,worker-boundary-probe --lib --target $target `
  video::process::tests::boundary_contract_worker_bootstrap_reports_early_exit `
  -- --ignored --exact --nocapture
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

The production 10-second startup timer remains active until the controller validates the decoder initialization acknowledgement. It and the 60-second lifetime timer request Job Object termination on Windows timer-queue callbacks, which can run late and exclude sleep; they are not kernel-enforced wall-clock deadlines. The 20-second per-process user-CPU limit is a kernel job limit, not a total CPU-instructions or kernel-time budget. Process creation and caller-owned synchronous input operations cannot be preempted. Reservations remain held until the owner observes failure or is dropped and reaps the worker.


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

`bootstrap.child_exit exit_code=0xC0000142` is `STATUS_DLL_INIT_FAILED`: the child failed during DLL initialization before the pipe handshake, so no confinement-denial or lifecycle assertion ran. This was observed with the console-subsystem library-test child; it does not identify a module or prove a missing ACL. The restricted-access and lifecycle probes now use the separate GUI-subsystem worker executable, with their modes gated behind `worker-boundary-probe`. Enable `worker-diagnostics` first; if a child still reports this status, use a loader trace in the disposable staged runtime. Do not broaden ACLs or change desktop/session policy based on this failure.

With the feature enabled in both worker and parent, fixed exit prefixes distinguish argument parsing (`0xE1xxxxxx`), private-pipe `CreateFileW` (`0xE2xxxxxx`, low 24 bits are the exact Win32 error), snapshot receive/map (`0xE3xxxxxx`), session startup/runtime (`0xE4xxxxxx`), peer PID mismatch (`0xE5xxxxxx`), unexpected handle validation (`0xE6xxxxxx`), and server-PID query (`0xE7xxxxxx`, low 24 bits are the Win32 error). Parent diagnostics translate these into fixed stages; raw PIDs and pipe names are never returned. Other exits remain unclassified.

The gated access probe returns a bounded numeric status record to the parent, which emits fixed `boundary_probe.*` stage names. `result=0` means the operation succeeded (access was allowed); non-success records include a fixed `win32_*` or `wsa_*` `std::io::ErrorKind` category and the exact raw OS error code (`0xFFFFFFFF` if unavailable). Stages distinguish file read-open, file write-open, loopback connect, and child spawn; no file path, port, or sentinel contents are logged. These diagnostics do not change the denial assertion.

Status tags preserve native result categories for non-success results: `wsa_timed_out`, `wsa_would_block`, and `wsa_connect_pending_timeout` are diagnostic failures, never network-denial evidence or a pass. The probe uses a nonblocking WinSock connect and accepts only an explicit `WSAEACCES` (`wsa_permission_denied`, raw code 10013) as network-denial evidence. A pending connect that does not resolve within 500 ms is reported separately and does not set the denial bit; the strict `0x0f` assertion therefore fails rather than treating timeout as proof. Before launching the restricted worker, the test positively verifies that its own loopback listener is reachable from the test process, and all probes target only that listener. This control distinguishes an absent/unreachable endpoint from an AppContainer denial, but does not itself prove a Windows policy denial. Microsoft documents that packaged-app loopback is blocked by default and requires explicit loopback exemptions/capabilities ([IPC loopback guidance](https://learn.microsoft.com/en-us/windows/apps/develop/communication/interprocess-communication#loopback)); WFP can silently drop packets, so timeout remains inconclusive ([Windows Firewall/WFP troubleshooting](https://learn.microsoft.com/en-us/windows/security/operating-system-security/network-security/windows-firewall/troubleshooting-uwp-firewall)). Child creation also recognizes exact Win32 error 367 (`ERROR_CHILD_PROCESS_BLOCKED`, “The process creation has been blocked.”) as OS-enforced child denial even when Rust classifies the I/O error as `Other`; this value is defined in Microsoft's [Win32 SDK `winerror.h`](https://github.com/microsoft/win32metadata/blob/main/generation/WinSDK/RecompiledIdlHeaders/shared/winerror.h) and [system error codes](https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes--0-499-). No other child-spawn error is accepted as denial.


Do not run the native probe against a non-self-owned file or non-loopback endpoint. Keep the PR draft until the exact Windows tuple, ACL staging, and all denial results are recorded. Startup/lifetime timer callbacks and the job user-CPU limit require native evidence; installer ACL policy and integration with SEC-001's draft session/lease contract are still missing. Successful probe output alone would not close those blockers or establish a general sandbox claim.
