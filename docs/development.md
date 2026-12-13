# Development workflow and local tooling

> **Current repository state:** The Rust workspace contains `ascii-core`, `ascii-convert`, `ascii-media`, `ascii-runtime`, `ascii-render`, `ascii-platform`, `ascii-scene`, and the Windows-only `apps/asciiwall` package. It provides the one-shot console image caller and a separate animated desktop GUI using the bounded scene runtime and experimental Windows host. Native/manual acceptance remains **NOT RUN**; no user desktop launch was performed. The desktop GUI's passive pointer/button observer is explicitly opt-in and disabled by default; see [Windows pointer feeds](platform/windows.md#pointer-and-window-feeds). Native transport/device-completion ownership, video/catalog/profiling interfaces and exercised subsets, and an installer/distributable release remain outstanding for #23.

The image caller runs with `cargo run --package asciiwall-windows --bin asciiwall-image -- <image-file> <licensed-font-file> [columns]` (the `asciiwall` binary name belongs to the headless CLI in `apps/cli`). It polls host lifecycle events, reconciles lease state from authoritative snapshots after event loss, presents replacement leases, and detaches only the current leases on exit using the desktop runner's host lifecycle contract. The separate persistent GUI runs with `cargo run --package asciiwall-windows --bin asciiwall-desktop -- [licensed-font-file]`, defaults to `%WINDIR%\\Fonts\\consola.ttf`, and offers native Pause/Resume/Stop controls. When a new display's attachment awaits Explorer, existing healthy leases continue animating while attachment retries remain bounded. Stop detaches its owned surface leases before exit. Both require Windows; do not infer native/manual acceptance from a successful compile.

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

## Contributor safety and workflow rules

- Never place external backlog files, personal media, proprietary fonts, or unredacted host paths in the repository.
- Never commit unverified placeholder manifests or fake CI passes.
- Keep documentation paths lowercase kebab-case and verify internal relative links before a pull request.
