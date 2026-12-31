# Build environment and toolchain

## Workspace setup

The workspace pins the tested stable Rust 1.100.0 toolchain in `rust-toolchain.toml`, uses Rust edition 2024 and Cargo resolver 3, and declares MSRV 1.100. This baseline passed the Windows/Linux/macOS core matrix in [PR #288](https://github.com/Astraive/asciiwall/pull/288). Revisit the MSRV if a future dependency requires a newer compiler. [S34](../research/source-register.md#s34)

The core-only check/test subset is implemented and runs without GPU drivers or FFmpeg. Add image, video, native-host, catalog, and profiling subsets only alongside exercised interfaces; do not create empty feature flags or require mutually exclusive `--all-features` builds.

## Development environments

Target-specific setup is published only after a CI or native build has demonstrated it. Until then each row below lists requirements to meet, not a proven recipe. The only environments proven so far are the three hosted runners recorded under [Verified workspace baseline](#verified-workspace-baseline), and only for the core subset.

| Target | Required development concerns | Setup record status |
| --- | --- | --- |
| Windows | Rust MSVC target (`x86_64-pc-windows-msvc`), MSVC build tools and a Windows SDK, compatible FFmpeg import libraries/DLLs, D3D12-capable test machine | Core subset proven on Windows Server 2025 x64; SDK/FFmpeg/D3D12 setup not yet proven |
| macOS | Xcode command-line tools/SDK, architecture-matched (arm64 vs x86_64) native libraries, AppKit main-thread integration, signing tests | Core subset proven on macOS 26.7.2 ARM64; Xcode/AppKit setup not yet proven |
| Linux X11 | X11 development/runtime libraries for chosen features, Vulkan driver, desktop-manager test sessions | Core subset proven on Ubuntu 26.04.1 x64; X11/Vulkan setup not yet proven |
| Linux Wayland | Wayland client development/runtime dependencies, selected compositor, protocol bindings, Vulkan driver | Not yet proven |
| Plasma/GNOME | Separate supported shell-version environment and integration build/test tooling; record the exact shell version tested | Not yet proven |

Exact package-install commands belong in platform-specific contributor setup once CI proves them. Do not claim one `apt install` command covers every distribution, or that cross-compilation replaces native desktop testing. A setup record, once published, states the OS build, session type or compositor, GPU/driver, and the clean-machine log it was derived from; prerequisites must match an environment that actually built.

## Verified workspace baseline

The first cross-platform build used rustc/Cargo 1.100.0 and passed on GitHub-hosted Windows Server 2025 (x64), Ubuntu 26.04.1 LTS (x64), and macOS 26.7.2 (ARM64) runners in [PR #288](https://github.com/Astraive/asciiwall/pull/288).

The matrix runs:

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo check --locked --package ascii-core --no-default-features
cargo test --locked --package ascii-core --no-default-features
cargo tree --locked --package ascii-core --edges all
```

## Proposed verification commands

Status of each command (unavailable means the tool or crate it needs does not exist yet; do not report it as run):

| Command | Status |
| --- | --- |
| `cargo fmt --all -- --check` | Available |
| `cargo clippy --workspace --all-targets -- -D warnings` | Available |
| `cargo test --workspace` | Available |
| `cargo test -p ascii-package` | Available when the crate is present |
| `cargo test -p ascii-convert` | Available when the crate is present |
| `cargo bench -p ascii-convert` | Unavailable until benchmarks are implemented |
| `cargo run -p xtask -- verify-docs` | Unavailable until `xtask` exists; use `python scripts/check-repository.py` meanwhile |
| `cargo run -p xtask -- package --target <target-triple>` | Unavailable until `xtask` and packaging are implemented |

These unavailable commands describe intended repository tooling only. Run platform-specific feature subsets (for example `cargo check --package ascii-core --no-default-features`) rather than an impossible cross-platform `--all-features` combination when features are mutually exclusive; add a subset only alongside the interface it exercises.

The [named feature subset audit](../development.md#named-feature-subsets) checks profiling across all targets. Only the Windows-only settings ACL, file-locking, and restricted resource-worker bindings reached through scene storage and loading are allowed; other OS API dependencies are rejected.

## Development safety

### Fixtures, packages, and secrets

- Use disposable local test fixtures for malformed media; generate them under a temporary directory and delete them afterwards. Never commit personal media or proprietary fonts.
- Never run an untrusted package's scripts; packages contain no scripts and nothing in the build or test flow may execute package content.
- Signing credentials stay outside local default environments and are not exposed to pull-request validation or fork builds. Only a protected release environment may hold them, and unsigned local builds are the default.

### Emergency Stop

A wallpaper host in debug mode must expose an emergency Stop that works independently of its tray. The tray is optional: the Linux tray can need a particular backend and may be absent, so the launcher and the CLI remain control entrypoints for Open Settings and Stop when no tray backend exists.

Documented ways to stop, none of which may depend on the tray:

1. CLI: `asciiwall wallpaper stop --display <id>` detaches the owned wallpaper and reveals the existing background (see [command reference](../cli/command-reference.md)).
2. Launcher: the application launcher entry exposes Stop and Open Settings.
3. Debug host: the debug build provides its own Stop control that does not route through the tray or the possibly hung native host. On Windows the `asciiwall-desktop` debug host (`apps/asciiwall/src/bin/asciiwall-desktop.rs`) ships a "Stop and exit" button in its control window (no tray exists) that requests playback stop and destroys the window, so it works with the tray absent or disabled. The Windows control is implemented but its manual run with a hung host is not yet recorded (see below); the macOS and Linux debug hosts do not exist yet, so for those targets this remains a requirement, not a shipped feature.

When verifying, disable the tray, hang the native host, and confirm Stop still restores the original background; record the environment with the result.

### Diagnostics separation

GPU validation layers, profiling, and verbose tracing are developer-only features, enabled explicitly in local development and off by default. Release builds retain structured failures without logging sensitive input or full media paths. Keep profiling and verbose traces in a separate developer location from ordinary support bundles. The default support bundle (`asciiwall doctor --export`) is redacted and must contain no signing secret, private trace, full media path, or hardware serial; users review it before sharing and it is never uploaded automatically.

## Settings app toolchain (ADR 0005)

The Tauri 2 settings app (`apps/asciiwall`, see [ADR 0005](../decisions/0005-daemon-and-tauri-settings-app.md)) adds a frontend toolchain on Windows: **Node 24** and **pnpm** (installed on the development machine), the **WebView2 runtime** (part of Windows 11), and the Tauri CLI pinned as the `@tauri-apps/cli` devDependency in `apps/asciiwall/ui/package.json`. No global npm tools are installed; every tool runs through `pnpm exec` from the committed `pnpm-lock.yaml`. The always-on daemon (`apps/daemon`) needs none of this and builds with Cargo alone. The exact build commands are documented in [development workflow](../development.md#settings-app-frontend-build) once APP-002 lands them.
