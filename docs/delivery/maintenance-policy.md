# Maintenance policy: dependency freshness, support facts, post-launch regressions (REL-009)

Status: **policy and recurring checks defined; no refresh cycle has been executed and no support promotion receipt exists yet.** Nothing here claims an advisory scan, benchmark, assistive-technology run or key rehearsal was performed. Scope is Windows x64 plus portable crates; macOS and Linux refresh items are deferred by user decision.

Related: [supply chain](../security/supply-chain-and-updates.md), [license review](license-review.md), [CI and release](ci-and-release.md), [source register](../research/source-register.md), [assumptions](../research/assumptions-and-open-questions.md), [catalog key operations](../security/catalog-key-operations.md).

## 1. Recurring refresh

Cadence: monthly, before every release candidate, and out of band for any advisory touching a shipped dependency. Weekly automation is provided by `.github/workflows/dependency-review.yml` (inventory and ledger gates) and Dependabot for actions and pip tooling.

Every refresh opens one tracking PR whose description records:

| Item | Record |
| --- | --- |
| Tool snapshot | `rust-toolchain.toml` channel, `cargo --version`, pinned `cargo-audit 0.22.2`/`cargo-deny 0.20.2` (from the `scripts/advisory_receipt.py` receipt), Python tool pins from `.github/requirements-security.txt` |
| Advisory DB snapshot | Commit hash and date of the RustSec database actually used, as recorded in `advisory-receipt.json` by `scripts/advisory_receipt.py`; an audit without a recorded snapshot is not evidence, and a receipt with status `stale` is not a clean scan |
| Lockfile/source/config review | `git diff Cargo.lock`, new or changed registry/git sources, `Cargo.toml` feature changes, build scripts, `.cargo` and toolchain config |
| Architecture/feature inventory | `cargo tree --workspace --locked --target x86_64-pc-windows-msvc -e features` and duplicate report (`cargo tree -d`); the workflow uploads both |
| License | `python scripts/license_ledger.py check` must pass; regenerate with `generate` and review the diff |
| Specialist review | Any added/updated parser, decoder, FFI, `unsafe`, build-script or native-library change needs a named reviewer for unsafe/native code (not the author) |

Rules: a clean report means "no match in that snapshot", not safe. Do not bump the toolchain, a graphics crate and the FFmpeg profile in the same PR unless they are one coherent family (below).

## 2. Coherent family updates and regression gate

Graphics family (wgpu, windowing, raw-window-handle, image/codec crates and any crate sharing their types) moves as one change; mixed versions that compile only through duplicated types are rejected. The FFmpeg profile follows [license review](license-review.md) and is pinned by the ledger.

Before new release support is promoted, rerun and attach results for the affected areas:

- decoder and malformed-input corpus (including fuzz smoke where a target exists);
- confinement / worker isolation tests;
- format and package round-trips;
- native lifecycle tests on the named Windows host;
- accessibility checks on the named Windows host with the assistive technology used (if none was run, record "not-run");
- installer/package verification (`verify-artifact`);
- named-machine quality and performance comparison against the previous release tuple.

A gate that was not executed is recorded as `not-run` with the missing host; it blocks promotion of the claim it would support but not unrelated updates. Output is a **support promotion receipt**: tuple (OS build, GPU/driver, toolchain, dependency lock hash), each gate result, evidence links, owner, date.

## 3. Support facts and known issues

Refresh OS, MSRV, wrapper, key-operation and rights research at the same cadence. Update [source-register](../research/source-register.md) snapshot dates only after re-reading the source, and record observed evidence in the relevant decision document. Unsupported and experimental labels are preserved unless a promotion receipt exists; a missing refresh never upgrades a claim.

Known-issue register (kept in the tracking issue or `docs/delivery/risks-and-spikes.md`), one row per issue:

| Field | Content |
| --- | --- |
| Id / title | stable short id |
| Reproduction | minimal steps or fixture, environment tuple |
| Affected versions | first-bad / fixed or "open" |
| Workaround | supported mitigation, or "none" |
| Owner / next review date | named person and date |

## 4. Post-launch triage

Inputs are sanitized, opt-in, locally produced reports and public advisories. No telemetry, account or network service is required or implied; reporters attach a report file by choice.

1. Intake: confirm the report is sanitized (no media, paths or personal data); otherwise ask for re-export, do not store the original.
2. Classify: crash, security advisory, compatibility, regression. Security issues follow the private disclosure path in [supply chain: incident response](../security/supply-chain-and-updates.md#incident-response).
3. Minimize: with the reporter's consent, reduce to a rights-cleared synthetic fixture recorded with license, source and SHA-256; commit only the fixture.
4. Fix or mitigate with a regression test; keep backward compatibility, read-only fallback and rollback rules: older packages stay readable, the last known valid binary stays available, and failed verification leaves existing wallpapers usable.
5. Record in the known-issue register; publish affected versions and hashes without user media.

Rehearsals: at least once per release cycle, run the incident procedure (stale advisory, bad release rollback) and the catalog key compromise/rotation rehearsal from [catalog key operations](../security/catalog-key-operations.md) in the nonproduction namespace, and record date, participants and findings. No rehearsal has been recorded yet.

## 5. Evidence status

| Criterion | State |
| --- | --- |
| Recurring refresh procedure and automation | defined here; workflow added; first cycle not run |
| Family update and regression gate | defined; no update promoted |
| Support-fact refresh and known-issue tracking | defined; no refresh observed |
| Triage, rollback and rehearsal rules | defined; no rehearsal run |
