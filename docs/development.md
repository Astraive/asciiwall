# Development workflow and local tooling

> **Current repository state:** The Rust workspace contains `ascii-core`, `ascii-convert`, `ascii-media`, `ascii-runtime`, `ascii-render`, `ascii-platform`, `ascii-scene`, and the Windows-only `apps/asciiwall` package. It provides the one-shot console image caller and a separate animated desktop GUI using the bounded scene runtime and experimental Windows host. Native/manual acceptance remains **NOT RUN**; no user desktop launch was performed. The desktop GUI's passive pointer/button observer is explicitly opt-in and disabled by default; see [Windows pointer feeds](platform/windows.md#pointer-and-window-feeds). The core-only, image, video, native-host, catalog and profiling interfaces are exercised through [named feature subsets](#named-feature-subsets). Native desktop acceptance and installers are tracked by their own platform and release tickets; macOS/Linux compilation evidence is deferred by user decision.

The image caller runs with `cargo run --package asciiwall-daemon --bin asciiwall-image -- <image-file> <licensed-font-file> [columns]` (the `asciiwall` binary name belongs to the headless CLI in `apps/cli`). It polls host lifecycle events, reconciles lease state from authoritative snapshots after event loss, presents replacement leases, and detaches only the current leases on exit using the desktop runner's host lifecycle contract. The always-on wallpaper daemon runs with `cargo run --package asciiwall-daemon --bin asciiwall-daemon -- [licensed-font-file]`, defaults to `%WINDIR%\\Fonts\\consola.ttf`, and is controlled from its tray icon (Open AsciiWall, Pause/Resume, Scenes, Quit) and the CLI; it has no windows of its own (APP-001). `python scripts/measure-daemon.py` measures it against the efficiency budgets on a cloaked surface that never touches the real desktop. When a new display's attachment awaits Explorer, existing healthy leases continue animating while attachment retries remain bounded. Stop detaches its owned surface leases before exit. Both require Windows; do not infer native/manual acceptance from a successful compile.

The desktop control window also offers Particles, Matrix, Starfield, Wave, and Noise scene buttons. A failed scene preparation retains the previous selection; scene selection neither enables observation nor synthesizes pointer effects. Native scene appearance and interaction remain unverified.

## Current repository tooling and prerequisites

To inspect, validate, and work on the current repository and local external backlog (`../.issues/`), you need:

- **Python 3.12+** (standard library only; no third-party pip packages required for repository or backlog checkers).
- **PowerShell 7+** (`pwsh`) for `scripts/publish-issues.ps1`, `scripts/configure-github.ps1`, `scripts/check-powershell.ps1`, and `.githooks/install.ps1`.
- **Git** (configured for LF normalization via [`.gitattributes`](../.gitattributes) and [`.editorconfig`](../.editorconfig)).
- **GitHub CLI (`gh`)** — optional for local development; required only for read-only API inspection or explicitly authorized remote configuration/publication runs.

## Local repository and convention checks

These scripts inspect repository files (excluding Git metadata and build/cache directories) and work on a **fresh clone without requiring `../.issues/`**:

| Check | Exact command | Scope |
|---|---|---|
| Repository integrity & link check | `python scripts/check-repository.py` | Validates JSON syntax, balanced Markdown code fences, relative Markdown links and heading fragments inside the repo, and ensures no forbidden external backlog/ledger files were committed |
| Requirement traceability audit | `python scripts/check-traceability.py` | Verifies R01-R36 each link an existing spec, defined work units, responsible issues and EC-001-120 failure ranges with an explicit planned/exercised evidence status; no orphan work unit or edge case; summary crosswalk agrees; documentation index lists every document |
| Commit / PR title conventions | `python scripts/check-conventions.py --message-file <path>` | Validates Conventional Commit subject format `type(scope): subject [TICKET-ID]` and rejects `Co-authored-by` trailers case-insensitively |
| PR title check | `python scripts/check-conventions.py --title "type(scope): subject [TICKET-ID]"` | Mutually exclusive alternative to `--message-file` for checking a proposed pull-request title |
| PowerShell validation | `pwsh -NoProfile -File scripts/check-powershell.ps1` | Parses repository `.ps1` files with PowerShell's AST parser without executing them |

CI runs these checks through [repository-checks.yml](../.github/workflows/repository-checks.yml). [security-analysis.yml](../.github/workflows/security-analysis.yml) scans workflow Python dependencies; Rust dependency/license audit policy remains pending.

## External backlog regeneration and dry-run commands

The 356-ticket backlog, coverage slices, and derived reports stay strictly outside both Git repositories in `../.issues/` (excluded defensively by [`.gitignore`](../.gitignore)). Full tool behavior is documented in [backlog validation](backlog-validation.md) and [backlog publication](backlog-publication.md).

```bash
python scripts/validate-backlog.py
python scripts/validate-backlog.py --backlog-root ../.issues --source-root . --json
python scripts/validate-backlog.py --write-reports
```

Never copy local reports or `../.issues/` contents into Git. Live issue publication requires explicit authorization.

## Opt-in Git hooks and commit rules

Repository hooks live under `.githooks/` and are opt-in. The maintainer identity applies only to initial infrastructure setup; future contributors use their own identity. No `Co-authored-by` trailers are permitted by project convention.

## Rust workspace workflows and feature boundaries

The workspace uses the toolchain pinned in `rust-toolchain.toml`. Run scoped checks for touched packages and targets; native desktop acceptance additionally requires manual verification on Windows. The desktop host remains experimental and its native/manual acceptance is **NOT RUN**. Keep an emergency Stop path reachable without a system tray.

## Named feature subsets

`scripts/feature-subsets.py` declares the workspace's additive feature subsets. Each subset names the packages and features that exercise one interface family, the tests that prove it, and the crate families that must never appear in its normal dependency tree. No subset needs `--all-features`, and the portable union builds in one command, so the subsets are never mutually exclusive.

| Subset | Packages and features | Never in the dependency tree |
|---|---|---|
| `core-only` | `ascii-core --no-default-features` | any crate outside the workspace |
| `image` | `ascii-media`, `ascii-convert` | GPU, FFmpeg, networking, windowing, OS API bindings |
| `video` | `ascii-media --features clip-zstd` | GPU, FFmpeg, networking, windowing, OS API bindings |
| `native-host` | `ascii-platform` (Windows only) | FFmpeg, networking |
| `catalog` | `ascii-runtime --features catalog`, `ascii-library` | GPU, FFmpeg, networking, windowing |
| `profiling` | `ascii-runtime` metrics and benchmark reports | GPU, FFmpeg, networking and windowing; Windows API bindings are limited to the existing configuration storage and restricted package worker paths |

```bash
python scripts/feature-subsets.py list            # matrix and test commands
python scripts/feature-subsets.py audit           # cargo tree boundary audit, no compilation
python scripts/feature-subsets.py run             # audit, every subset's tests, then the combined build
python scripts/feature-subsets.py run image video # selected subsets only
python scripts/test_feature_subsets.py            # unit tests for the matrix and audit rules
```

CPU contract tests therefore need neither GPU drivers nor FFmpeg. The native video decoder is the additive `video-ffmpeg` feature of `ascii-media`, which links only the repository's restricted worker package. Portable subsets are audited for every target (`cargo tree --target all`); the Windows-only `native-host` subset is audited for the host target. macOS/Linux hosts are deferred by user decision.

## Contributor safety and workflow rules

- Never place external backlog files, personal media, proprietary fonts, or unredacted host paths in the repository.
- Never commit unverified placeholder manifests or fake CI passes.
- Keep documentation paths lowercase kebab-case and verify internal relative links before a pull request.

## Settings app frontend build

The settings shell frontend lives in `apps/asciiwall/ui`. The mock server, browser accessibility check, and snapshots do not start or contact the wallpaper daemon. Use Node 24, pnpm 9.15.4, and Microsoft Edge on Windows:

| Task | Command |
|---|---|
| Install frontend dependencies | `pnpm --dir apps/asciiwall/ui install --frozen-lockfile --ignore-scripts` |
| Typecheck, lint, formatting and unit tests | `pnpm --dir apps/asciiwall/ui typecheck`, `pnpm --dir apps/asciiwall/ui lint`, `pnpm --dir apps/asciiwall/ui format:check`, `pnpm --dir apps/asciiwall/ui test` |
| Frontend with mocked Tauri IPC | `pnpm --dir apps/asciiwall/ui dev:mock` |
| Headless Edge accessibility and keyboard checks | `pnpm --dir apps/asciiwall/ui check:browser` |
| Headless Edge UI snapshots | `pnpm --dir apps/asciiwall/ui snapshots` (includes `#/gallery` in mock mode only) |
| Frontend assets for the native host | `pnpm --dir apps/asciiwall/ui build` (writes `ui/dist`; does not build an executable) |
| npm production licence gate | `python scripts/npm_license_check.py apps/asciiwall/ui` |

The component gallery uses a frame from the packaged Pulse program fixture. Check it against the engine with `cargo test --locked -p ascii-scene --test scene_player settings_preview_fixture_matches_engine_output`. To regenerate it after an intentional renderer change, set `ASCIIWALL_UPDATE_UI_FIXTURES=1` for that command and review the updated `apps/asciiwall/ui/src/components/fixtures/pulse-grid.json`.

The browser accessibility check and snapshots cover all nine settings routes and the mock-only component gallery in both Amber and high contrast. Set `EDGE_BIN` if Edge is installed outside the standard Windows locations. Snapshots are saved under the frontend's ignored `snapshots/` directory.

Home browser checks and snapshots also cover paused, preview-only, static fallback, disconnected, stopped and two-display states. In `dev:mock`, set the hash query `state` to select a fixture, for example `#/home?theme=high-contrast&state=two-displays`. Only the main mock output has a presented frame.

The accessibility check runs axe-core, including color contrast, after each page settles. In the gallery it uses browser keyboard input to check that Tab cannot focus controls behind the modal and that Escape closes it and returns focus to its opener. It exits nonzero on a failure and uses a disposable Edge profile and loopback mock server without writing reports or snapshots. These checks do not replace manual accessibility testing or exercise native Tauri IPC. The production bundle never imports the mock entry.

The always-on daemon (`apps/daemon`, `asciiwall-daemon`) builds with Cargo alone; its efficiency harness is `python scripts/measure-daemon.py` (APP-001). See [app design](ui/app-design.md) for the snapshot harness and the daemon budgets.
