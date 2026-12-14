# Contributor workflow and engineering conventions

## Getting oriented

Read the root guide, architecture contracts, relevant subsystem spec, and task plan before editing. Start with a small independently testable issue. Do not create every planned crate/module just to match the target tree; boundaries should be exercised by real behavior.

Rust code follows standard module/type naming; documentation filenames/folders are lowercase kebab-case. Public APIs include ownership, cancellation, error, and resource-limit behavior. Native unsafe code stays in reviewed adapter modules with explicit safety invariants.

### Contributor entry path

1. Root guide: [start-here](../start-here.md), then [development](../development.md).
2. Architecture contracts: [crate boundaries](../architecture/crate-boundaries.md), [data model and contracts](../architecture/data-model-and-contracts.md), [process model and IPC](../architecture/process-model-and-ipc.md), [capabilities and fallbacks](../architecture/capabilities-and-fallbacks.md).
3. The subsystem spec for the area you touch (see the [documentation index](../documentation-index.md)).
4. The task plan: [implementation backlog](implementation-backlog.md) and [milestones and dependencies](milestones-and-dependencies.md).

Pick an issue by the behavior it delivers and whether it can be finished and tested independently of unstarted work. A crate or module that exists only to match the target tree is not a deliverable; add it when real behavior needs it.

## Development loop

Write a focused failing test, verify its intended failure, implement the minimal complete behavior, run the targeted and affected regressions, inspect the diff, and commit the work unit. For native behavior, include the manual reproduction and exact environment rather than a mock-only claim.

A new feature includes requested/effective settings behavior, capability denial, reduced-motion/power interaction, cleanup, and documentation. A bug fix includes a minimized regression fixture where possible. Never commit personal media or proprietary fonts to reproduce a failure.

Each change records which of these evidence kinds it provides: a focused failing test (with the observed intended failure), targeted or regression tests that ran, and, for native behavior, the manual reproduction plus the exact environment (OS build, session/compositor, GPU/driver, permissions). An environment you did not have is recorded as not-run, never as covered by a mock.

## Architectural boundaries

Core crates must not import UI/native/network dependencies for convenience. FFmpeg-specific ownership does not leak into `ascii-core`. Packages do not execute code. Shell bridges do not decode untrusted media. The optional downloader cannot be invoked by a scene node.

Changing a shared frame/settings/package/IPC contract requires updating every consumer and the conformance fixtures. Keep format migrations separate from unrelated visual refactoring. Introduce new capability flags instead of silently changing the meaning of existing ones.

### Shared-contract migration discipline

For any change to a shared frame, settings, package, or IPC contract:

- List every consumer (producers, readers, host bridges, CLI, library tooling) and update each in the same change or in a stacked change that lands before the contract change is relied on.
- Update the conformance fixtures, including at least one fixture for the old and the new form when a migration is involved.
- State the version decision explicitly (see [VERSIONING](../../VERSIONING.md)): bump, additive capability, or no wire change, with the reason.
- Put format migrations in their own PR, separate from visual, algorithmic, or UI changes, so a reviewer can trace the contract change alone.
- Add a new capability flag or field for new meaning. Never reinterpret an existing flag or value (semantic drift); old readers must keep their old behavior.

Reviewer trace: from the changed contract, find each consumer and each fixture, and confirm every one changed or is explicitly justified as unaffected.

## Review checklist

Is input validated before allocation/native calls? Are buffers/handles owned long enough? Are queues bounded? Does cancellation leave partial state? Can stale generations overwrite current work? Does this collect unnecessary information? Does it work without optional permissions/network? Does it preserve user originals and desktop input?

Also check: are public API ownership, cancellation, error, and budget behavior stated, and is every unsafe adapter documented with its safety invariants? Is behavior defined when an optional capability is denied?

Parser, FFI, IPC, and release-pipeline changes require specialist review: the PR names a reviewer who owns that area (see [GOVERNANCE](../../GOVERNANCE.md) and [SECURITY](../../SECURITY.md)), and a general approval does not substitute. Unsafe adapter changes are not merged without the invariants reviewed.

Security-sensitive parser/FFI/IPC/release changes need additional review. Benchmarks include quality comparison and named hardware. An optimization that changes output must document its tradeoff.

### Feature contribution checklist

- [ ] Requested versus effective behavior is defined and visible.
- [ ] Capability denial behaves as documented.
- [ ] Reduced-motion and power-saving interaction is covered.
- [ ] Cleanup on cancel/shutdown is tested.
- [ ] Docs are updated.

## Issue reports and discussion

Use sanitized `doctor` output, clear expected/actual behavior, exact OS/compositor/GPU, reproduction steps, and rights-cleared minimal fixtures. A missing capability is a feature/support limitation, not automatically a bug. Keep private source files and full paths out of public logs.

Bug report fields: sanitized `doctor` output, expected versus actual, OS/compositor/GPU, reproduction steps, a rights-cleared minimal fixture (record license, source revision, SHA-256), and whether the failure was reproduced on real hardware or only in a mock. Remove personal media, proprietary fonts, usernames, and full paths before posting.

## Community art contributions

The second repository follows the separate rights/review policy. Original procedural recipes are encouraged. A contribution does not need an online account inside the app; ordinary open-source repository workflows handle review. No paid backend or hosted content service is a project prerequisite.

## Review walkthroughs

- Shared-contract change: reviewer starts at the changed contract, lists consumers and fixtures, checks the version decision and that migration is isolated, then confirms capability flags rather than redefined meanings. The result is a change that is complete and testable on its own.
- Native bug fix: reviewer checks the sanitized reproduction and environment tuple, the minimized licensed regression fixture, privacy of attached logs, unsafe invariants if touched, and that real-environment evidence is separated from mock-only tests.

## Documentation upkeep

Every published claim about support, performance, compatibility, or security links to evidence. Research snapshots expire; refresh dependency and platform facts when preparing a release. Keep open questions visible rather than burying uncertainty under an enthusiastic feature list. The recurring refresh, regression gate and post-launch triage procedure is in the [maintenance policy](maintenance-policy.md).
