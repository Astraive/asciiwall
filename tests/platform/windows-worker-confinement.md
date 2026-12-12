# Windows restricted media-worker evidence

This is a native, ignored test recipe, not evidence that Windows confinement has passed. The worker launch requests an AppContainer with zero capabilities, a private package-SID named-pipe ACL, child-process denial, and the existing bounded Job Object. No unrestricted fallback is permitted. Read [SEC-002's restriction decision](../../docs/security/untrusted-media-and-packages.md#platform-restriction-plan) and the VID-001 Windows FFmpeg build recipe in [dependency selection](../../docs/tech-stack/dependency-selection-and-version-policy.md#vid-001-windows-ffmpeg-source-build) first.

## Prerequisites

- A clean Windows host/build tuple supported by the planned release; this recipe does not promote Windows support.
- The pinned FFmpeg 9.1 runtime/provenance produced by the VID-001 recipe, with `$env:FFMPEG_DIR` set.
- The `ascii-media-video-worker.exe` and the `ascii-media` library unit-test executable built for the same target with `--features video-ffmpeg`.
- The test executable's directory must be included in `RuntimeDirectories`. The staging script adds a non-inheriting `Traverse` ACE for `ALL APPLICATION PACKAGES` on each runtime directory and non-inheriting `ReadAndExecute` ACEs only on the named worker, three pinned DLLs, and optional test executable. These runtime binaries are readable by all AppContainer packages (the ACL is not profile-specific); no user-media path is granted, and PATH is unchanged.

The Unicode environment block is explicit and minimal: it contains the current user's `LOCALAPPDATA` (required for AppContainer profile resolution) and the Windows directory as `SystemRoot`; the test-only worker probe adds its single nonce/PID marker. No other parent variables (including `PATH`) are inherited. If either required value cannot be queried within the fixed buffer, launch fails closed.

Follow the build setup in the VID-001 recipe. In addition to its worker and `video_decode` test artifacts, compile the library unit-test executable with:

```powershell
cargo test --no-run --locked -p ascii-media --features video-ffmpeg --lib --target $target --message-format=json
```

Use the exact library-test executable emitted by that Cargo invocation (under `target/$target/debug/deps`), and stage the runtime beside it:

```powershell
$unitTestExe = 'C:\path\from\cargo\ascii_media-<hash>.exe'
$runtimeDirectory = Split-Path -Parent $unitTestExe
pwsh -File tools/ffmpeg/stage-test-runtime.ps1 `
  -InstallRoot $env:FFMPEG_DIR `
  -WorkerExe $workerExe `
  -RuntimeDirectories $runtimeDirectory `
  -TestExecutable $unitTestExe
```

The user-provided path above is a placeholder for the actual Cargo artifact, not a script default. The AppContainer must be able to traverse the full path to the test executable on the chosen host; the staging helper adds a traverse ACE only to the runtime directory, so an inaccessible ancestor is a staging/environment failure, not a denial pass.

## Deterministic native scenarios

Run the AppContainer denial scenario explicitly; it is ignored by default and intentionally uses only a self-owned temporary sentinel, a loopback listener owned by the test, and a child process that the test would kill/reap if policy unexpectedly allowed it:

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg --lib --target $target `
  video::tests::boundary_contract_appcontainer_denies_user_file_loopback_and_child_process `
  -- --ignored --exact --nocapture
```

Pass requires all four checks to be denied with `PermissionDenied`, no listener connection, unchanged sentinel bytes, worker process reaped, and resource leases released. Any allowed access, non-permission error, setup failure, or unavailable capability is a failure/unsupported result, never a pass. No desktop interaction, external network, user media, or unrelated process is used.

The private pipe's package-only DACL has a separate ignored full-trust-client denial test:

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg --lib --target $target `
  video::process::tests::boundary_contract_worker_pipe_denies_nonpackage_client `
  -- --ignored --exact --nocapture
```

The following existing launch tests are also ignored because the spawned test harness must be AppContainer-readable; run them on the same staged host when checking bootstrap and lifecycle behavior:

```powershell
cargo test --locked -p ascii-media --features video-ffmpeg --lib --target $target `
  video::process::tests::boundary_contract_worker_bootstrap_never_inherits_through_concurrent_launch `
  -- --ignored --exact --nocapture
cargo test --locked -p ascii-media --features video-ffmpeg --lib --target $target `
  video::process::tests::boundary_contract_worker_bootstrap_reports_early_exit `
  -- --ignored --exact --nocapture
```
### Failure diagnostics

Test builds emit safe stage-only records such as `[ascii-media-sec005] stage=process.create_restricted_worker win32=0x00000005`. `profile.*` reports HRESULT/profile setup, `pipe.*` reports ACL/endpoint/I/O failures, `process.*` reports job/attribute/process creation, `bootstrap.*` reports connection, peer checks, and child exit status, and `worker.*` reports protocol/job failures. These records contain no paths, PIDs, pipe nonces, handles, sentinel contents, ports, or decoded media. The child is deliberately launched without inherited standard handles, so inspect parent-side `bootstrap.child_exit`, `bootstrap.connect_start`, or `pipe.complete_io` records if its test harness exits before connecting.

`bootstrap.child_exit exit_code=0xC0000142` is `STATUS_DLL_INIT_FAILED`: the child failed during DLL initialization before the pipe handshake, so no confinement-denial assertion ran. The status does not identify a module or prove a missing ACL. The current probe child is the Cargo library-test executable (the staged PE is console-subsystem and imports the MSVC CRT); the product worker entry point is a separate Windows-subsystem executable. Treat this as a probe-runtime failure, not a pass or a confirmed CRT cause. Resolve it with a loader trace or an AppContainer-compatible probe executable in the disposable staged runtime; do not broaden ACLs or change desktop/session policy based on this status alone.


Do not run the native probe against a non-self-owned file or non-loopback endpoint. Keep the PR draft until the exact Windows tuple, ACL staging, and all denial results are recorded. The current code has no autonomous startup/CPU/wall-clock deadline, no installer ACL policy, and no integration with SEC-001's draft session/lease contract; successful probe output alone would not close those blockers or establish a general sandbox claim.
