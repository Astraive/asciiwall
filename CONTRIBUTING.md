# Contributing to AsciiWall

Thank you for contributing to AsciiWall (`Astraive/asciiwall`). Before writing code or documentation, read [docs/start-here.md](docs/start-here.md), [docs/delivery/contributor-workflow.md](docs/delivery/contributor-workflow.md), [docs/development.md](docs/development.md), and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## Repository Stage and Scope

AsciiWall is currently in its **design, backlog-tooling, and repository-infrastructure baseline** (pre-implementation).

- Do **not** create empty Rust crate skeletons, placeholder `Cargo.toml` manifests, or no-op workflow stubs solely to mirror the target directory layout in [docs/architecture/repository-structure.md](docs/architecture/repository-structure.md) ([docs/delivery/contributor-workflow.md#getting-oriented](docs/delivery/contributor-workflow.md#getting-oriented)).
- Every change must truthfully state what was verified versus what remains unimplemented.
- Community wallpaper recipes, artwork metadata, and catalog submissions belong in the companion repository [`Astraive/asciiwall-library`](https://github.com/Astraive/asciiwall-library), not inside `Astraive/asciiwall`.

## Ownership and Community Scope Boundaries

Two repositories, two owners. Pick the route that matches your change; the maintainer (`@NeerajCodz`, see [GOVERNANCE.md](GOVERNANCE.md)) is the review contact for both.

| You want to... | Where it goes | Review route |
| --- | --- | --- |
| Fix or extend Rust algorithms, `ascii-core`, native adapters, CLI, schemas, or repository tooling | `Astraive/asciiwall` (this repository) | Pull request here, checked against [docs/delivery/contributor-workflow.md](docs/delivery/contributor-workflow.md) |
| Propose wallpaper recipes, artwork metadata, attribution, or catalog entries | [`Astraive/asciiwall-library`](https://github.com/Astraive/asciiwall-library) | Pull request there, checked against [docs/library/contribution-and-review.md](docs/library/contribution-and-review.md) |
| Report a vulnerability, or a crash caused by an untrusted file | Private advisory per [SECURITY.md](SECURITY.md) | Never a public issue, PR, or attachment |

### Engine versus artwork repository

- The engine repository owns code, specs, schemas, and a **small, properly licensed fixture corpus** plus bundled first-run scenes. It must not accumulate a large media collection under `assets/` ([docs/architecture/repository-structure.md](docs/architecture/repository-structure.md)).
- The artwork repository owns community metadata and recipe review. It consumes a **pinned shared CLI/engine release** to validate submissions rather than copying engine code ([docs/library/repository-structure.md](docs/library/repository-structure.md)).
- Every fixture needs recorded provenance, redistribution permission, and a hash ([docs/library/licensing-and-attribution.md](docs/library/licensing-and-attribution.md)).

### Newcomer paths

1. **Rust algorithms and native adapters:** start from a ticket in the engine repository, follow the test-first loop below, keep `ascii-core` free of UI/native/network dependencies, and record the exact platform tuple for any native claim.
2. **Declarative creator submissions:** submit data-only metadata and recipe definitions to the artwork repository. Submissions are reviewed as data; they never include scripts, shaders, hooks, or binaries.
3. **Security concerns:** use the private route in [SECURITY.md](SECURITY.md). Do not attach untrusted media, secrets, or host paths to issues or pull requests.

### What the project does not promise

- No account system, hosted service, analytics/telemetry, marketplace, or free-hosting guarantee exists or is implied.
- Distribution of the static catalog is manual and optional; maintainers decide cost and rights questions case by case.
- Any optional online service requires an explicit product and privacy decision recorded in [docs/decisions/](docs/decisions/) before work starts ([docs/security/privacy-and-network-policy.md](docs/security/privacy-and-network-policy.md)).
- The 36 starter wallpaper recipes ([docs/library/starter-wallpaper-catalog.md](docs/library/starter-wallpaper-catalog.md)) are **design briefs**, not finished artwork, until licensed assets, a preview, and review exist. No document may claim the app or artwork is complete before then.
- The community cannot grant observation permissions (capture, input, or screen access) and cannot add executable hooks; those remain user-controlled and out of v1 packages ([docs/security/plugin-and-shader-policy.md](docs/security/plugin-and-shader-policy.md)).

## Prerequisites and Local Verification

Current repository checks use Python 3.12+ (standard library only), PowerShell 7 (`pwsh`), and Git:

```sh
python scripts/check-repository.py
python scripts/check-conventions.py --title "docs(repo): clarify policy links [DOC-001]"
pwsh -NoProfile -File scripts/check-powershell.ps1
```

Wait for actual Rust/cargo tooling to exist in later milestones before running `cargo` workflows; do not invent passing Rust or native test claims before those prerequisites exist ([docs/quality-gates.md](docs/quality-gates.md)).

## Native Developer Setup and Safety

Platform-specific setup (MSVC/Windows SDK/FFmpeg/D3D12, Xcode/AppKit, X11/Vulkan, Wayland, Plasma/GNOME shell versions) is listed with its proof status in [build environment and toolchain](docs/tech-stack/build-environment-and-toolchain.md); there is no universal Linux package command. Use disposable malformed fixtures, never run package scripts, and keep signing secrets out of local and pull-request environments. Debug wallpaper hosts must keep Stop reachable without the tray (CLI `asciiwall wallpaper stop`, launcher); keep GPU validation, profiling, and verbose traces separate from redacted support bundles.

## Opt-In Local Git Hooks

To catch broken links, PowerShell syntax issues, or non-compliant commit messages locally before pushing, install the opt-in repository hooks ([.githooks/README.md](.githooks/README.md)):

```powershell
pwsh -NoProfile -File .githooks/install.ps1
```

This configures **only** repository-local `core.hooksPath = .githooks`. It does **not** alter your global Git configuration, `user.name`, `user.email`, or commit history, and never rewrites files silently.

## Commit Messages, PR Titles, and Identity Rules

Pull requests are merged into `main` with merge commits (squash is disabled), so your PR title and every commit subject must follow the format. Both local commit subjects (`commit-msg`) and PR titles (`scripts/check-conventions.py`) enforce:

```text
type(scope): subject [TICKET-ID]
```

- **Allowed `type` values:** `feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`
- **Required `scope`:** lowercase kebab-case matching `^[a-z0-9][a-z0-9-]*$` (for example `docs`, `repo`, `ci`, `convert`, `platform`)
- **Required `[TICKET-ID]`:** `[A-Z][A-Z0-9]*(?:-[A-Z0-9]+)+` (for example `[PRJ-004]`, `[REL-009]`, `[ENG-001]`, `[DOC-001]`)
- **No `Co-authored-by` trailers:** any `Co-authored-by:` line (case-insensitive) anywhere in a commit message or PR description is rejected.
- **No Dependabot bypass:** Dependabot cannot append trailing ticket IDs via supported `dependabot.yml` commit-message settings, and CI intentionally enforces strict PR titles for all PRs without bot exemptions. A maintainer triages automatic dependency PRs and renames the PR title to append the stable dependency-freshness owner (`[REL-009]`, or a dedicated upgrade/security ticket) before merge, re-triggering the `pull_request` `edited` check.
- **Contributor identity:** commit using your own Git `user.name` and `user.email`. Do not enable automatic DCO/sign-off injection or rewrite other contributors' history.
- **Historical baseline:** initial documentation PR `#1` (`3801d37`) and the already-committed original documentation navigation repair (`c321475`) preceded repository convention checks and remain preserved in history as-is.

See [docs/issue-conventions.md](docs/issue-conventions.md) for ticket taxonomy, labels, and milestones.

## External Backlog Boundary

Detailed local backlog records (`356` tickets across `asciiwall` and `asciiwall-library`) and derived reports live **outside** Git in `` `../.issues` `` ([docs/backlog-validation.md](docs/backlog-validation.md), [docs/backlog-publication.md](docs/backlog-publication.md)):

- **Never** copy `.issues/`, `publication-ledger.json`, `publication-ledger.lock`, or `reports/` files into either Git repository.
- **Never** commit links pointing to `../.issues/...` or invented GitHub issue numbers prior to authorized publication.

## Engineering and Review Standards

Once application and host development starts, follow [docs/delivery/contributor-workflow.md](docs/delivery/contributor-workflow.md):

1. **Test-first loop:** write a focused failing test, confirm the intended failure, implement the minimal complete behavior, and run targeted plus affected regression checks.
2. **Architectural boundaries:** keep `ascii-core` free of UI, native host, FFmpeg, and network dependencies; `.asciiwall` v1 packages are strictly declarative data (never executable scripts or arbitrary shaders); desktop shell bridges never decode untrusted media.
3. **Platform evidence:** native desktop behavior requires manual reproduction and an exact environment tuple (OS build, session/compositor, GPU/driver, capabilities), never mock-only claims.
4. **Shared contracts:** changes to frame/settings/package/IPC contracts update every consumer and conformance fixture, state the version decision, keep migrations separate from unrelated visual changes, and add capabilities instead of changing existing meaning. Parser/FFI/IPC/release changes need specialist review ([docs/delivery/contributor-workflow.md](docs/delivery/contributor-workflow.md#shared-contract-migration-discipline)).
5. **Privacy and rights:** never commit personal media, proprietary fonts, tokens/secrets, or unredacted host paths. Any third-party dependency, font, codec build flag, or fixture requires verified license and notice records ([docs/library/licensing-and-attribution.md](docs/library/licensing-and-attribution.md)).
6. **Security reports:** never open a public PR or issue for an undisclosed vulnerability; follow [SECURITY.md](SECURITY.md).

## Related Policies

- [GOVERNANCE.md](GOVERNANCE.md) — maintainer ownership, review policy, and bootstrap branch protection
- [SECURITY.md](SECURITY.md) — private vulnerability disclosure and security invariants
- [SUPPORT.md](SUPPORT.md) — support channels and platform tuple boundaries
- [VERSIONING.md](VERSIONING.md) — independent SemVer and draft format versioning
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) — community participation standards
