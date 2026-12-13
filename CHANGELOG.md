# Changelog

All notable changes to this repository will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and future releases will follow [VERSIONING.md](VERSIONING.md) and [docs/release-process.md](docs/release-process.md).

## [Unreleased]

**Repository status:** Early Rust implementation with Windows one-shot image CLI and separate persistent animated desktop GUI. Windows host remains experimental; native transport/device completion is absent and native/manual acceptance is **NOT RUN**. Installer/distributable release, video, catalog, profiling, and complete #23 feature acceptance remain outstanding.

### Added
- Added CNV-011 bounded parallel density conversion: `convert_density_workers` with stable row tiles, a shared `ConversionWorkerPool` (aggregate byte and worker-slot admission, pooled scratch reuse), and `GenerationController` publication that lets only the current generation publish. Output is identical to serial conversion for every worker count; error diffusion stays serial. macOS/Linux deferred by user decision.
- Integrated artistic adjustments, staged caching, pointer mapping, CLI contour mode and temporal structural conversion in `ascii-convert` (CNV-003, CNV-004, CNV-009, CNV-010). `ConversionSettings::with_adjustments` adjusts fitted, cell-aligned lattice samples before density, structural, color-fit and contour matching, keeping letterboxes as background. `ConversionPipeline` caches normalized, fitted, adjusted and matched stages under separate identities, so tint-only changes skip decode and matching. `GridMapping`/`PointerTarget` serve preview and pointer consumers. `asciiwall convert` adds `--matcher contour`, contour thresholds and adjustment flags. `TemporalStructuralConverter` adds motion-aware glyph hysteresis with reset and generation rules. macOS/Linux deferred by user decision.
- Added COR-006 hierarchical cancellation and bounded shutdown to `ascii-runtime`. `cancel` adds application, assignment, source, and job scopes with child-generation invalidation, commit-gated publication that discards stale output, and permission revocation that clears bounded sensitive history right away. It also adds a Stop-first priority inbox and a hung-worker supervisor with a 2 s heartbeat timeout and a 500 ms cancellation grace. `shutdown` adds the ordered shutdown sequence with documented normal, logout, and controller-loss grace periods, plus a diagnostic resource ledger. `asciiwall-desktop` now runs the sequence on its UI owner thread and uses logout periods after `WM_ENDSESSION`.
- Added the SCN-008 internal `builtin.fire` generator: a bounded `u16` heat-field simulation (cooling, turbulence, fuel, optional gust with zero fallback and no signal feed), embers/hearth/still presets, reduced-motion still frame, live and exact-export sRGBA snapshots, and a documented fuel-zero decay rule. `fire` stays absent from scene 1.0/1.1 node registries ([SCN-008](docs/engine/procedural-scenes.md#scn-008-bounded-fire-simulation-internal-engine-capability)).
- Added the SCN-010 `builtin.clock-typography` generator: allowlisted clock formats and bounded text laid out aspect-aware through the immutable glyph table, host-supplied start timestamp and fixed UTC offset (no wall-clock or locale reads), refresh only when the displayed unit changes, four documented presets, a frozen reduced-motion variant and exact offline export. Internal engine capability only; draft-v1 scenes still reject text/clock kinds ([SCN-010](docs/engine/procedural-scenes.md#scn-010-clock-typography-safe-text-and-clock-deterministic-export)).
- Added the SCN-007 `builtin.solid` generator: a static `#RRGGBBAA` fill using the table's space glyph with alpha preserved, opaque-black/opaque-neutral/transparent presets, zero simulation ticks, and live and exact-export sRGBA snapshots ([SCN-007](docs/engine/procedural-scenes.md#scn-007-solid-scene-frames-no-animation-baseline)).
- Added COR-010 consumer-side IPC integration in `ascii_ipc::commands` and `HostSupervisor`: a first-party `Handler` over the SEC-001 transport with strict payloads, live generation/revision scope, deterministic `revision_conflict` with the current revision, a bounded request-ID job ledger readable after disconnect (`wallpaper.status` with `job`), a gated commit that creates at most one host per assignment, fresh host connection generations that invalidate stale tickets/descriptors and release mapped slots, and the per-assignment retry/circuit-breaker default (proposed, not measured). Contract test: `cargo test -p ascii-ipc --test ipc_consumer`. Desktop process wiring and CLI integration remain open; macOS/Linux deferred.
- Added the REL-002 license ledger (`docs/delivery/license-ledger.json`: 255 Rust packages with scope/features/obligations, the reviewed LGPL-only FFmpeg 9.1 profile, fixtures, packaging inputs), third-party notice/source-offer inputs under `packaging/third-party-notices/`, and `scripts/license_ledger.py` (`generate`, `check`, `notices`, `verify-artifact`) which hashes an unpacked distribution against the ledger. Patent/jurisdiction review, independent reviewer sign-off and a built artifact comparison remain pending; macOS/Linux deferred ([REL-002](docs/delivery/license-review.md)).
- Added SEC-008 catalog key operations to `ascii-library`. Threshold-signed trust roots separate offline root keys from online catalog keys and support revocation and two-sided threshold rotation. `verify_catalog_with_root` also enforces allowed catalog IDs and HTTPS origins, rejects executable URLs, reused sequences and catalog validity windows over 31 days, and checks downloaded package size and SHA-256. Failures never change installed packages. A nonproduction rehearsal with throwaway keys and the operations, compromise-recovery and limitations guide are in [catalog key operations](docs/security/catalog-key-operations.md). No production keys, key ceremony or catalog host exist yet.
- Added SEC-006 offline privacy boundaries: a lockfile/source dependency audit (no HTTP, TLS, telemetry, crash-upload or tray APIs), offline refusal of network sources for every core operation, local-data rules (referenced originals, no home indexing, no persisted cursor trajectories or window titles), an uninstall plan that never deletes referenced originals, identifier-free portable exports, and an off-by-default `catalog` controller feature with disclosure, approved HTTPS origins, bounded redirects/payloads/retries, cancellation and user-initiated links ([SEC-006](docs/security/privacy-and-network-policy.md#implementation-status-sec-006)). The firewall-denied run, catalog transport and installer remain NOT RUN or unimplemented.
- Recorded the SEC-002 Windows worker-confinement spike (primitives, probe outcomes, resource limits, decoder compatibility, go/no-go) and added `ascii_media::ConfinementEvidence`/`IsolationState`, which fail closed to `reduced isolation` or `trusted input only` and refuse untrusted community media unless every check is contained ([SEC-002](tests/platform/windows-worker-confinement.md#sec-002-confinement-spike-decision)). Network, DNS and nested media I/O denial and the disposable-VM manual probe remain open.
- Added trust-separated CI/release workflows (native build matrix, protected integration, release preparation, restricted signing/attestation, separate library release), a workflow trust-policy lint, and a hashed release manifest generator/verifier that gates signing inputs ([REL-001](docs/delivery/ci-and-release.md#workflow-implementation-map)). Signing keys, pinned advisory/license tooling, and the sandbox fork-PR exercise remain open.
- Scene selection now retains the prior scene and recovery frame until the replacement is actually presented on all current Windows leases; failed attempts redraw or retire surfaces for recovery. This does not implement saved assignment revisions or complete WPH-002.
- Added experimental desktop controls for bounded Particles, Matrix, Starfield, Wave, and Noise scene selection. A failed or unavailable switch retains the previous scene; pointer observation remains opt-in. Native visual and interaction acceptance remain open.
- Added deterministic export for caller-supplied first-party scene generators. Matrix Rain can snapshot a live or exact offline step into the presenter's validated ASCII frame, preserving configured sRGBA8 and the immutable glyph-table binding. Portable registry, native host integration, safe-motion evidence and interaction remain open ([SCN-002](docs/engine/procedural-scenes.md#scn-002-matrix-rain-generator-partial-issue-remains-blocked)).

- Bounded assignment preparation to one in-flight worker or unacknowledged completion, atomically ordering dispatch start against cancellation and returning busy requests for retry ([COR-003](docs/architecture/runtime-state-machine.md)); GPU and aggregate resource accounting remain separate.
- Distinguished preserved, invalidated, and indeterminate assignment-switch outcomes, with bounded host reconciliation and explicit active-resource retirement ([COR-003](docs/architecture/runtime-state-machine.md)); native replacement is not implemented.
- Added CFG-007's exact 17 portable effects and transition descriptors and resolver constraints that retain requested values while applying caller-supplied bloom capability and accessibility fallbacks. Flash suppression now replaces only requested `glitch` transitions with `fade` and retains request provenance. Added controller persistence/reopen/reset, synthetic v1 migration, atomic-invalid-batch rollback, stale-revision, package provenance, and distinct package/assignment composition regressions. Production registry, renderer, transition, and UI consumers remain unintegrated.
- Implement rational PTS-to-monotonic media scheduling, diagnostic timestamp repair, pause/rate/seek rebasing, and bounded output presentation timing in the portable runtime clock ([VID-003]).

- Added opt-in deterministic Bayer-8 and Floyd–Steinberg density dithering with bounded work, memory, cancellation, and versioned cache identity; ordered quantization brackets distinct measured glyph coverages ([CNV-006](docs/engine/color-and-image-processing.md#dithering)).
- Added a bounded, read-only Windows desktop hierarchy probe in `ascii-platform`. The feasibility report records the failed clear-color attempt without promoting Windows support ([WND-001](tests/platform/host-probe.md)).
- Added consent-gated Windows pointer and window observers with bounded event handling, safe unknown hit classifications, explicit revocation, and independent physical cursor sampling. Detected protected-session notifications take priority over queued observations and gate further callback collection before teardown. Native acceptance remains unverified; no Windows support claim is made ([WND-003]).
- Require session notifications and an active WTS session before Windows observation, and withdraw feeds when session connectivity cannot be verified ([WND-003]).
- Defined the portable WPH-001 v1.2 capability, event, fallback and surface-lease contract with bounded reconciliation, canonical host health and generation-checked retirement. No production host or platform support claim is added.
- Added generation-checked coordinate transforms, bounded event ordering, clock mapping, and stale-input policies to `ascii-core` ([COR-007](docs/architecture/event-model-and-coordinate-spaces.md)).
- Added `ascii-render`, a bounded wgpu presenter for host-owned targets with packed cell records, an engine glyph atlas, baseline background/glyph draws, and a static-frame cache ([RND-001](docs/engine/gpu-rendering.md)). This is not a native wallpaper host or support claim.
- Added padded immutable FNT atlases with bounded same-device reuse, integer `textureLoad` by default, opt-in linear filtering, and queue-safe retirement. At the byte ceiling, new admissions fail without eviction; hosts reclaim idle generations separately. Offscreen fractional-scale goldens are recorded, but native rapid Apply, physical-device migration, and retirement evidence remain unverified ([RND-002](docs/engine/gpu-rendering.md)).
- Added bounded, headless `.txt` and `.ans` serialization to `ascii-render`, with strict glyph checks, LF-terminated rows, ANSI16/256/truecolor SGR, linear-light alpha compositing, nearest-palette selection, and all-or-error output ([VID-010](docs/engine/pre-rendering-and-export.md#terminal-safety)).
- Added a bounded Windows display adapter that builds shared `ascii-core` snapshots from synthetic descriptors and active targets correlated with caller-owned per-monitor-aware HWNDs and `MonitorIdentity` values. Native capture uses physical `GetMonitorInfoW` bounds, `QueryDisplayConfig`, and `GetDpiForWindow` as per-monitor evidence while keeping transforms 1:1 in physical-pixel coordinates. It reuses caller monitor IDs, groups cloned target paths by source HMONITOR, and rejects ambiguous/changing topology without partial snapshots. `WindowsHost` does not yet expose the HWNDs, so PRJ-001 is not wired to this path. Physical calibration and desktop acceptance remain unverified.
- Added the deterministic `ascii_scene::render_calibration` diagnostic renderer in `ascii-scene`, with numbered cells, corner markers, a phase line, optional pointer, and explicit sanitized monitor-label opt-in. It renders caller-owned character storage and is not evidence of native desktop presentation.
- Added the experimental Windows `WindowsHost` library adapter with hidden-first-frame Explorer placement, generation-checked owned surfaces, and bounded recovery ([WND-002](docs/platform/windows.md#surface-lifecycle)). The read-only hierarchy probe is unchanged; application integration and native acceptance remain separate.
- [INT-001] Added a separate `asciiwall-desktop` Windows GUI binary using the bounded deterministic scene runtime and experimental Windows host, with keyboard-accessible Pause/Resume/Stop controls, bounded Explorer retry, and opt-in global pointer and mouse-button observation. The pointer halo is confined to the routed monitor. Session lock or unavailability revokes observation, displays a reason and explicit re-consent prompt, and never re-enables observation automatically. Native/manual UI verification remains **NOT RUN**; transport/device completion is not implemented.

- Added headless CLI conversion with density and shared structural matching, source-color fitting, explicit monochrome colors, terminal palettes, bounded offscreen PNG, typed errors, and staged output publication ([CLI-001]).
- Initial repository MIT license ([LICENSE](LICENSE), `Copyright (c) 2026 Astraive`).
- Frozen 100-document research and engineering specification pack (`docs/`, merged in PR `#1` at `3801d37`), plus documentation verification report ([docs/quality/documentation-verification.md](docs/quality/documentation-verification.md)).
- External local-backlog validation and dry-run publication tooling (`scripts/validate-backlog.py`, `scripts/publish-issues.ps1`, [docs/backlog-validation.md](docs/backlog-validation.md), [docs/backlog-publication.md](docs/backlog-publication.md)); live issue creation requires explicit authorization for the requested scope.
- Repository policies, governance, versioning policy, and community standards ([README.md](README.md), [CONTRIBUTING.md](CONTRIBUTING.md), [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md), [SECURITY.md](SECURITY.md), [SUPPORT.md](SUPPORT.md), [GOVERNANCE.md](GOVERNANCE.md), [VERSIONING.md](VERSIONING.md), `.editorconfig`, `.gitattributes`) (`[PRJ-004]`).
- GitHub templates, ownership, release categories, Dependabot configuration, and CI/convention checks (`.github/`, `.githooks/`, `scripts/check-repository.py`, `scripts/check-conventions.py`, `scripts/check-powershell.ps1`, `scripts/configure-github.ps1`) (`[PRJ-004]`).
- Central planning and architecture entrypoints (`docs/plan.md`, `docs/roadmap.md`, `docs/architecture.md`, `docs/development.md`, `docs/issue-conventions.md`, `docs/dependency-graph.md`, `docs/quality-gates.md`, `docs/requirements-traceability.md`, `docs/platform-support.md`, `docs/release-process.md`, `docs/references.md`, `docs/github-setup.md`) (`[PRJ-004]`).
- Milestone-scoped publication with required ancestor containers, fail-closed hard-dependency boundaries, explicit publisher-account checks, deferred out-of-scope references, and scope-isolated ledger verification (`[PRJ-004]`).
- Append-only `-CreateMissing` issue-publication mode in `scripts/publish-issues.ps1` with durable `creation_batch` pinning, read-only preservation of existing issues and ledger records, milestone ownership isolation, per-item non-`Status` project custom-field GraphQL batching, offline preview basis reporting, and an isolated scope/preservation regression (`scripts/test-publisher-scope.ps1`) documented in [docs/backlog-publication.md](docs/backlog-publication.md).
- Full `356`-issue planning publication across `Astraive/asciiwall` (`278`) and `Astraive/asciiwall-library` (`78`) (`39` protected foundation issues plus `317` newly verified `-CreateMissing` issues including `asciiwall/M1`), confirmed by an independent REST/GraphQL audit (`354` native parent edges, `576` native hard blockers including `38` cross-repo edges, `356` Project 4 issue items with zero drafts, and unchanged protected issue/project metadata) documented in [docs/setup-audit.md](docs/setup-audit.md).
- Dependency-free `crates/ascii-core` COR-001 contracts for bounded ASCII frames, allocator-safe grid preflight, reusable owned cell storage, cancellation, typed displayable errors, and zero-copy validated raster views, with behavior-focused integration tests; updated the [data model contract](docs/architecture/data-model-and-contracts.md) and [E01 implementation plan](docs/plans/engine-implementation-plan.md).
- Re-ran QA-102 EC-006–EC-008 portable conversion scenarios against corrected CNV-001 head `63e145e228b9ec335294e4ea7961ae04af9a0e57`: actionable typed HDR/profile errors, stable black/white/flat density conversion, and padded-stride visible output/padding invariance passed; focused tests (5), workspace tests (90), formatting, and strict Clippy passed. [The edge-case matrix](docs/quality/edge-case-matrix.md) records exact source hashes, environment, and command outcomes. EC-009/EC-010 remain not run, QA-004 #35 remains a hard dependency, and no recorder receipt or full acceptance is claimed.
- Added a QA-102 PR #341 hosted-evidence path that uses the QA-004 recorder from its exact unmerged PR #310 commit and records source, binary, fixture, and exact Actions-run identities for portable EC-006–EC-008/EC-010 component tests; EC-009 restricted-worker/UI remains explicitly not run and no human/native/product acceptance is claimed.
- Require each QA-102 hosted component receipt to run its exact compiled test, reject missing or ignored outcomes, and retain structured hashed execution logs. Fixture identities bind generated bytes and generator/dependency sources; this does not establish scenario or native acceptance.
- COR-009 content cache identities for conversion, video, and GPU-derived results; source-observation revalidation, byte-budget LRU eviction with explicit resource leases, shared-root accounting and serialized store publication, disk-space reservations, and loss-safe transactional output with recoverable partial artifacts.
- Added `ascii-core` package, assignment, and local monitor identities; immutable package-release and assignment-binding conflicts; generation-stale-result guards; and a fixed v1 package-release wire descriptor with exact golden and rejection vectors ([COR-002]).
- Bounded `ascii-convert` glyph tables with measured cell-clipped masks, descriptors, deterministic fingerprints, and typed font-validation failures ([FNT-001](docs/engine/glyph-matching-and-fonts.md)).
- Restricted FNT-001 glyph-table construction to the privately stored `GlyphRepertoire` validated against printable ASCII, block elements, and Braille, with regression coverage for unsupported Unicode scalars.
- Added `ascii-media` PNG/JPEG decoding with content sniffing, strict PNG/JPEG validation, normalized owned RGB/RGBA frames, EXIF orientation, explicit color-capability errors, cancellation, and operation/shared-resource preflight budgets (`[IMG-001]`).
- Added a build-accurate `ascii-media::image_capabilities()` report; all WebP pixel-decoding variants remain disabled (`[IMG-002]`).
- Added bounded WebP RIFF chunk/padding validation and animated-input classification without decoding pixels; disabled the previous WebP codec because its lossless allocation path exceeded the proven scratch envelope (`[IMG-002]`).
- Documented the IMG-002 still-WebP blocker: no authenticated, confined media-worker boundary exists in this branch, and the prior `image-webp` 0.2.4 VP8L Huffman-group allocation is not bounded by canvas size; WebP pixel-decode flags remain disabled pending full worker and codec proofs.
- Consolidated APNG support into the single `png.animated` capability flag to prevent contradictory reports (`[IMG-002]`).
- Added 8- and 16-bit APNG composition, including separate-default-image variants, linear-light OVER blending, and 16-bit blend/disposal history before 8-bit output rounding (`[IMG-003]`).
- Added bounded APNG and GIF timeline composition with full-canvas frames, source-over/transparency, background/previous/preserve disposal, a 10 ms duration floor, 24-hour loop and 256-frame ceilings, finite/infinite play semantics, cancellation, and shared preview/export frame selection (`[IMG-003]`). WebP pixels/animation remain disabled; application/CLI preview/export is not present.
- Added allocation-free source-profile/range provenance to `ColorDescription`/`DecodedFrame`; unsupported profiles and ranges remain typed capability errors without ICC/HDR conversion (`[IMG-002]`).
- Kept generic `ColorDescription::srgb()` provenance unspecified and made malformed EXIF Orientation/ExifIFD metadata fail with typed encoded-data errors instead of silent fallback (`[IMG-002]`).
- Reject duplicate EXIF ColorSpace tags in PNG and JPEG rather than ignoring later conflicting values (`[IMG-002]`).
- Added deterministic media-admission mutation and short-stream recovery coverage, plus a seeded image-decoder fuzz workspace (`[IMG-004]`).
- Added a channel-ordered cross-format admission, cancellation, malformed-input, and retry scenario using retained PNG/GIF output and concurrently admitted APNG/JPEG inputs (`[IMG-004]`).
- Added a fail-closed Windows AppContainer launch for the VID-001 media worker, with no capabilities, child-process denial, private handle-only IPC, bounded job resources, deferred resource release after worker exit, and opt-in native probes and diagnostics. Native confinement is not yet proven, and installer support remains out of scope ([SEC-005](tests/platform/windows-worker-confinement.md)).
- Added Windows worker startup and lifetime termination timers and a Job Object user-CPU limit; startup remains timed through the initialization acknowledgement. Ignored native lifecycle probes use the feature-gated GUI worker. Timer callbacks are scheduling-dependent, caller I/O is not preempted, and native evidence and SEC-005 acceptance remain outstanding.
- Serialized Windows restricted worker profile setup and process creation within one controller using a bounded, fail-closed launch gate; cross-process coordination and native regression evidence remain outstanding.
- Explicit `ascii-convert` sRGB/linear-light normalization, opaque-background compositing, alpha-preserving transparent-layer source-over, profile warnings, and typed HDR rejection ([CNV-002](docs/engine/color-and-image-processing.md)).
- Added decoder-to-converter EC-008 coverage using a rights-cleared odd-width PNG and borrowed `DecodedFrame::view()`; verified EC-010 through the existing bounded-JPEG decoder regression without duplicating it. Focused/workspace tests, formatting, and strict Clippy pass. EC-009 restricted-worker/UI, QA-004 #35 evidence receipt, and native/manual scenarios remain not-run. [The edge-case matrix](docs/quality/edge-case-matrix.md) records the exact CNV-001 base and portable evidence; QA-102 acceptance remains open.
- Persisted a rights-cleared 1024×1024 EC-010 JPEG fixture with a pinned SHA-256 and added a public-decoder regression requiring `Error::BudgetExceeded(BudgetKind::RasterBytes)` under a 1 MiB raster cap. No current-head run receipt is claimed; EC-009/worker/UI, QA-004 #35 receipt, native/manual evidence, and full QA-102 acceptance remain outstanding ([edge-case matrix](docs/quality/edge-case-matrix.md)).

- Strengthened EC-006–EC-008 QA-102 regressions with exact public HDR/profile error messages, decoded flat-image normalization and output checks, and odd-width decoder-row conversion assertions (`[QA-102]`).
- Added QA-101 deterministic consumer-boundary regressions for EC-001–EC-003 and EC-005, including allocation-request instrumentation, converted crop/fit samples, and contrasting transparent hidden-color fixtures; the public EC-004 decoder→converter regression is present and passed at exact QA-101 head `22c3d0cd69b82d045d9541382c6d6bb67d6bdd72`. Portable repo-quality/Ubuntu/macOS/Windows CI (`44918439177`) and security CI (`44918439199`) passed. This is automated regression coverage only: the authenticated acceptance receipt and reviewer-linked/native/manual evidence are absent; required host/session/GPU/permission/result metadata remain incomplete, and hard prerequisite QA-004 #35 remains incomplete. No user-visible app feature or ticket acceptance is claimed.
- Added a dedicated hosted QA-101 EC-001–EC-005 GitHub Actions matrix for Ubuntu, macOS, and Windows that archives run output and QA-004 records from the recorder pinned at `fb20e84ec196c421b954b90985dc2217a35767c6`. The run manifest’s test-output and QA-004 record locators are relative to the downloaded artifact root and checked against the upload layout. These records identify automated CI only; independent human review, authenticated acceptance, and native/product acceptance remain absent.
- Added offline evidence recording and synthetic decoder/host controls (`scripts/evidence.py`, `scripts/test_evidence.py`, `tests/evidence/`): seven distinct evidence levels with required hashes and environment/permission/reviewer metadata, absent native environments enforced as `not-run`, exact CPU-grid diffs, sanitized logs, and bounded per-type retention. The new evidence tests run on Linux, macOS, and Windows, including Windows NTFS handle tests. Documented usage, evidence limits, and outstanding native procedures in [test strategy](docs/quality/test-strategy.md).
- Added bounded structural patch descriptors and deterministic glyph-candidate shortlisting with stable ranking, semantic identities, and a shared raster budget for retained patches and shortlist scratch. Failed or cancelled shortlists release their scratch ([CNV-007](docs/engine/glyph-matching-and-fonts.md)).

- Added bounded CNV-008 structural reconstruction over CNV-007 area-aware shortlists, with deterministic candidate ties, CNV-005 candidate-specific palette fitting, an optional temporal glyph-change penalty, and aggregate whole-operation work preflight ([CNV-008](docs/engine/glyph-matching-and-fonts.md)).
- Added named strict-cell presets for printable ASCII/space, Unicode blocks, Braille, and their union, plus deterministic scalar-specific validation, fixed-cell metric classification, and matcher-identical single-glyph previews ([font contract](docs/engine/glyph-matching-and-fonts.md)). Native/editor integration remains pending.
- Added a bounded ASCII clip v1 reader with glyph-table, header, frame-index, payload-range, CRC-32, glyph-index, and decoded-memory validation. It accepts mandatory uncompressed complete frames and rejects optional codecs not enabled by v1 flags ([FNT-002](docs/engine/ascii-clip-format.md)).
- Bounded `ascii-runtime` handoff queues, buffer leases, completion acknowledgements, and shared concurrency/memory budgets ([COR-005](docs/architecture/resource-ownership-and-shutdown.md)).
- Added the COR-005 flood/Stop/producer-crash regression: fixed queue and slot bounds hold, urgent Stop is not blocked by frame traffic, stale or shifted descriptors are rejected, and leased slots are reclaimed only after completion acknowledgement or generation invalidation ([COR-005](docs/architecture/resource-ownership-and-shutdown.md#bounded-handoff)).
- Added COR-008 storage support for platform-specific roots, a versioned atomic JSON install registry, schema-validated configuration with last-good recovery, importer transaction journaling, bounded redacted diagnostics, and privacy-filtered portable exports, with focused storage transaction tests.
- Added a process-local `RasterToAsciiConsumer` that receives the bounded handoff, copies into construction-time budgeted scratch outside conversion, validates descriptor-derived raster/frame metadata, and invokes `ascii-convert`; it accepts shared fit/filter settings, explicitly rejects quality-patch requests without changing its configured policy, and retains the conversion's transform and sampling identity on `ConvertedFrame`. The returned wrapper retains its acknowledged lease/output permit until dropped, including across generation invalidation. This does not add a native mapping, production transport or decoder owner, crash/disconnect recovery, or GPU/device completion.

- [CNV-010] Add bounded media-time glyph hysteresis with strict motion-responsive thresholds, failure-safe resets, a monotonic generation barrier, and cancellation-safe budgeted staging ([quality evaluation](docs/engine/quality-evaluation.md)).

- [CNV-009] Add bounded contour-oriented conversion with validated contrast/edge thresholds, normalized tone/shape/orientation weights, structural shortlist reranking, deterministic empty-background policy, and complete contour cache identity. Source-generated regressions cover oriented silhouettes, low-contrast texture suppression, uniform fields, threshold validation, and visible tone loss.
- Added the first-party `ascii-scene` SCN-001 contract: validated typed parameters and descriptor limits, a sealed executable generator trait with generic `SceneRuntime`, SplitMix64 node/effect streams, bounded Q16.16 simulation, reusable character buffers, capability-filtered snapshots, deterministic normalized-pointer attraction and recorded-event replay, aggregate resource reservations, and exact-step export with explicit idle fallback. No CFG/PKG schema, application UI, wallpaper, thumbnail, or native consumer is added.
- Added `ascii-config` for typed P/A/O/S settings authority, requested/effective snapshots, revision-checked batch writes, bounded canonical TOML, atomic persistence, and explicit repair and backup recovery. Fixed-seed property cases and synthetic v1→v2 fixtures cover parser and persistence failures, rollback, and override preservation. The [CFG-001 implementation boundary](docs/settings/validation-and-migrations.md#cfg-001-implementation-boundary) records the remaining integration and evidence gaps.
- Added CFG-014's ten source-exact `startup.*`, `recovery.*` and `diagnostics.*` descriptors (seven application-policy `A`, three session-only `S`) and a `restore_policy` helper to `ascii-config`, with controller/resolver tests for bounds, wrong types, non-finite input, package/cross-scope source denial, session non-persistence, stale revisions, reset and synthetic v1 migration. No autostart registration, shell-readiness wait, crash-loop persistence, safe mode, diagnostics overlay/logging, settings UI, or full application registry is added.
- Added CFG-012's thirteen source-exact `accessibility.*` and `ui.*` application-policy (`A`) descriptors to `ascii-config`, a `LocaleTag` semantic validator for `ui.language`, and pure helpers for system-preference override, visible locale fallback, close-behavior recovery text and multi-output Apply confirmation. Controller/resolver tests cover bounds, wrong types, non-finite input, package/preset/assignment/session denial, stale revisions, reset and synthetic v1 migration. No settings UI, OS preference probe, tray, theme/scale rendering or full application registry is added.
- Added CFG-013's thirteen source-exact `storage.*` and `library.*` application-policy (`A`) descriptors to `ascii-config` through `storage_library_descriptors()`, with controller/resolver tests for bounds, wrong types, non-finite input, package/preset/assignment/session source denial, stale revisions, mixed-batch failure, reset and synthetic v1 migration. No cache, file watcher, log rotation, online catalog, download flow, settings UI, or full application registry is added.
- Added CFG-010's six source-exact `display.*` output-assignment (`O`) descriptors and an `effective_manual_scale` helper to `ascii-config`, with controller/resolver tests for bounds, wrong types, non-finite input, package/application source denial, stale revisions, reset and synthetic v1 migration. No settings UI, display topology, disconnect/missing-source runtime behavior, or full application registry is added.
- Added CFG-015's seven source-exact `export.*` application-policy (`A`, `job`) descriptors to `ascii-config`, plus `ExportJobSnapshot::bind`, which copies the effective export request into an owned snapshot (no live grid/FPS mutation) after checking per-frame pixels, RGBA8 memory and total pixel work against caller-supplied `ExportLimits`, original-inclusion rights review, overwrite consent and exact rational frame times. Tests cover bounds, wrong types, non-finite input, package/preset/assignment/session source denial, stale revision, mixed-batch failure, reset and synthetic v1 migration. No export UI, encoder, output writer or settings control is added.
- Added CFG-009's ten normative Privacy descriptor definitions to `ascii-config`, with application-only resolution, metadata-enforced fail-closed capability fallbacks that preserve requests, and v1 `privacy.crash-upload` false semantics. This is a registry fragment only; it adds no UI, network behavior, native observer, or full application registry.
- Added source-exact CFG-004 grid, font, and charset descriptors plus validated font-face and custom-glyph primitives in `ascii-config`; application registry, resource-budget/font-metric integration, package rights handling, and UI binding remain unverified ([CFG-004 boundary](docs/settings/validation-and-migrations.md#cfg-004-implementation-boundary)).
- Added a bounded SCN-002 matrix-rain stream generator with validated density/speed/trail/RGBA values, immutable borrowed glyph-table selection, per-column deterministic streams, and a no-update zero-speed path. This is a partial generator-core implementation only; schema-registry validation, rendered color, generic export, native safe-motion evidence and acceptance benchmarks remain blocked and are recorded in [procedural-scene limitations](docs/engine/procedural-scenes.md#scn-002-matrix-rain-generator-partial-issue-remains-blocked).
- Added bounded SCN-002 Matrix Rain streams with validated density, speed, trail length and RGBA; borrowed immutable glyph-table selection; independent deterministic column streams; and a no-update path for zero speed or zero density.
- Added `ascii-ipc` Windows named-pipe authentication, bounded control framing and replay, checked frame-slot ownership, and kill-on-close host-process supervision primitives ([SEC-001](docs/architecture/process-model-and-ipc.md#sec-001-windows-implementation-boundary)). No production desktop controller, CLI discovery, or native wallpaper acceptance is claimed.
- Added authenticated same-session `job.cancel` and bounded long requests to the Windows `ascii-ipc` adapter, with coalesced progress, an explicit cancellation/commit boundary, and replayable final outcomes. Headless regressions cover a self-owned child cancelling during a blocked job, same-logon child authorization denial, replayed control IDs, and cancel-versus-commit races. A late cancel cannot hide the original final; oversized committed results and indeterminate publication have distinct outcomes.
- Added Windows draft protocol 4 controller-to-owned-host frame sections: read-only handle duplication after kernel process verification, budgeted private snapshots, authenticated slot release, and bounded retirement of disconnected or ambiguous handoffs. Production frame routing and GPU completion are not implemented.
- Kept Windows IPC section memory charged to the shared budget until the pinned host exits, even if the listener is replaced after a retirement timeout.
- Added create-only Windows controller election, randomized first-instance pipe routes, and process-handle-pinned launcher rendezvous. Owned hosts inherit only the allow-listed query/wait handle. Independently launched CLI discovery still requires a trusted application authority.
- Added SCN-003's deterministic depth-projected starfield generator through SCN-001, with validated artist-facing count/speed/depth/RGBA values, scene-cap reporting, bounded preflighted state, immutable borrowed glyph-table mapping, approved-snapshot attraction/warp inputs, a 256-event admission ceiling with checked per-step scan work, reduced-motion behavior, exact presets, and a dedicated 27-case simulation benchmark. This remains generator-core only: executable draft-v1 registry validation, rendered RGBA, generic export, accepted FNT mapping, and native consumer remain outstanding ([procedural-scene limitations](docs/engine/procedural-scenes.md#scn-003-depth-projected-starfield-generator-partial-issue-remains-blocked)).
- Extended SCN-003 with deterministic fixed-step `ExportContext::execute_frame_with` replay of normalized pointer and button tracks, preserving event ordering and snapshot bounds without native capture. Starfield remains generator-core only: executable draft-v1 registry validation, rendered RGBA, accepted FNT mapping, and native consumer remain outstanding ([procedural-scene limitations](docs/engine/procedural-scenes.md#scn-003-depth-projected-starfield-generator-partial-issue-remains-blocked)).
- Added SCN-003 starfield snapshots from live and deterministic offline fixed-step replay. These produce the renderer's validated ASCII frame with configured sRGBA8, including alpha, and the immutable glyph-table binding. Shared draft-v1 registry validation, accepted FNT mapping, and native integration remain open ([SCN-003](docs/engine/procedural-scenes.md#scn-003-depth-projected-starfield-generator-partial-issue-remains-blocked)).
- SCN-003 offline starfield export can resume across individually budgeted exact-step calls, including the full 2,000-particle Warp preset at step 600. Resuming preserves recorded input and reuses one reserved runtime without raising the per-call ceiling.
- Added the partial SCN-004 deterministic wave field with bounded fixed-point phase, validated amplitude, frequency, speed and RGBA, calm/contour/still presets, immutable nearest-coverage glyph matching, and bounded live and deterministic exact-export sRGBA snapshots bound to the glyph table. Ripple effects, portable registry validation, accepted FNT mapping and native/application integration remain open; historical branch evidence does not verify the successor head, and successor checks and current performance remain unverified ([SCN-004](docs/engine/procedural-scenes.md#scn-004-deterministic-wave-field-partial-issue-remains-blocked)).
- Added the partial SCN-005 v3 seeded value-noise field, cloud/fine-noise/terrain presets, and live and exact-export sRGBA snapshots with immutable glyph binding. The source-branch fixture is historical evidence; successor checks, renderer execution, native integration, and performance acceptance remain unverified ([SCN-005](docs/engine/procedural-scenes.md#scn-005-seeded-noise-field-portable-generator-core-slice-issue-remains-open)).


- Added `ascii-package` draft v1 manifest/scene models, checked-in local Draft 2020-12 schemas, bounded schema-backed validation with duplicate-key rejection, declared-asset inventory reconciliation, portable-setting drift checks, exact fixtures, and package contract tests ([PKG-001](docs/package/manifest-schema.md)).
- Added PKG-003's closed v1 scene registry, bounded semantic preflight for graph topology, settings, resources and capability feeds, and regression fixtures for activation decisions. The preflight remains data-only and adds no runtime executor or host sensor integration.
- Added PKG-002 manifest semantic validation with portable path/reference checks, bounded package-inventory preflight, license-text evidence, and display-only author URL validation ([PKG-002](docs/package/manifest-schema.md)).

- Added caller-budgeted, cancellable linear-light artistic adjustments with a single output buffer and quantified edge response against the no-enhancement baseline (`[CNV-004]`).

- Added a toolkit-free registry-driven settings control model (`build_control`/`build_controls`) reporting kind, bounds, unit, default, reset target, requested/effective provenance, irrelevance explanations and export/persistence flags, plus a per-key CFG-006/CFG-009 persistence and rollback matrix ([CFG-004](docs/settings/validation-and-migrations.md), CFG-006, CFG-009).
- Added `ActivationReadyManifest`, `RoleEvidence` and a bounded magic sniff so a manifest is eligible to install only when observed content agrees with every declared type and role ([PKG-002](docs/package/manifest-schema.md)).
- Added generated-DAG, byte-bound and control-semantic scene tests, a full-CFG-registry portable-schema zero-drift test, and executable-payload, developer-mode and catalog-field boundary tests ([PKG-003](docs/package/scene-schema.md), [SEC-007](docs/security/plugin-and-shader-policy.md)).

### Changed

- Hardened portable handoff ownership: live completion tokens own a strong pool handle without slot-to-pool self-pinning; unacknowledged slots stay quarantined while any pool handle remains and until generation invalidation, while dropping the last handle releases pool memory and output permits. Dropped leases reclaim only after acknowledgement; one-slot freshness replacement validates before eviction; Stop now takes priority over repeated revocation; existing transition charges transfer without double counting. CPU handoff, slot writes, raster validation, and pixel callbacks now hold shared work permits, while each live output lease owns its permit directly until lease release/drop even if generation invalidation severs the slot. Focused regressions also race concurrent lease drop with completion acknowledgement and sustain concurrent revocation traffic while Stop is pending. Native OS/GPU transport remains unimplemented and is not claimed.

- Recorded the remaining COR-005 integration blocker: the process-local consumer is not a production transport owner or decoder/transition caller. Native mapping and transport ownership, producer-crash/disconnect recovery, production permit wiring, and GPU/device-completion evidence remain prerequisites; issue `#73` stays open.

- Repaired relative Markdown navigation across existing original root documentation entrypoints (`c321475`, committed after PR `#1` and prior to `[PRJ-004]`).
- Updated Project 4 registries and audit semantics for layout-specific grouping (`BOARD_LAYOUT` `verticalGroupByFields` columns / `groupByFields` swimlanes; 17 `TABLE_LAYOUT` views with one `group_by`, UI-only `slice_by`, and two ordered sorts). Configured and saved all table views in the authenticated Orca browser, reloaded all 18 views, verified native axes/sorts against GraphQL, and recorded UI slice reads plus screenshots under external `../.issues/reports/project-view-ui-verification.json`.
- Documented the PowerShell 7.5+ minimum requirement (`ConvertFrom-Json -DateKind String`) for `scripts/publish-issues.ps1` in [docs/backlog-publication.md](docs/backlog-publication.md).

### Fixed
- Report observation policy as blocking only when a feed was otherwise available, preserving truthful unknown/denied feed diagnostics ([PKG-003]).
- Require click-ripple's pointer-buttons and pointer-position feeds to be declared before preflight; unavailable required feeds block activation while optional feeds retain pass-through behavior ([PKG-003]).
- Reject package manifest assets whose MIME type or path extension falls outside the explicit v1 data, image, video, font, and ASCII-clip allowlist, including executable native/Wasm/script declarations even when inventory hashes and sizes match; this is metadata policy, not byte-content validation (`[SEC-007]`).


- Preserve clap help and argument parsing before Windows offline path checks, while retaining UNC rejection for conversion paths ([CLI-001]).
- Apply time scale once to Matrix Rain and budget exact exports by column updates and actual render passes rather than charging a full live refresh for every offline step ([SCN-002]).

- [COR-003] Preserve a security or forced assignment stop and its detach acknowledgement when later stop requests arrive.
- [COR-003] Cancel pending assignment preparation on session lock, display power-off, or host loss before hidden attachment, and retain blockers across stop and restart.
- [WND-002] Require an active Windows session and the default input desktop before attaching or resuming wallpaper. Retire leases before refreshing expired connectivity and recheck the session during attachment. Only explicit WTS lock/unlock notifications supply lock observations, and reconciliation preserves their original timestamps. Retain desired displays through disconnect and retry a failed resume enumeration before issuing replacement leases. Native RDP lifecycle acceptance remains pending.
- [WND-002] Treat a confirmed Explorer exit during the initial probe, target discovery, or attachment as shell loss: retire active leases and use bounded recovery, without recategorizing genuine placement errors.
- [INT-001] Bound wallpaper recovery when display enumeration keeps failing, treat attachment GPU faults as terminal, and revoke pointer consent when the observer worker faults.
- [INT-001] Withdraw pending pointer observations at protected-session notifications and reset the desktop consent control when the observer stops on a secure or unavailable desktop.
- [INT-001] Refuse pointer observation when Windows session notification registration fails or the WTS session is disconnected, even if Windows reports the default input desktop.
- [COR-009] Continue cache eviction past lock-blocked entries sharing an LRU tick; test identity
  changes for every GPU uniform independently.
- [COR-009] Reject symlink output destinations and retain dangling recovery paths; roll back
  published output on parent-directory sync failure with distinct staged/recovery paths.

- [COR-009] Preserve existing Unix output-file permissions during transactional replacement and
  create new outputs with owner-only permissions.

- [COR-009] Keep expanded-input and scratch capacity charged after reservation drop until a fresh
  host-space probe reconciles files that can survive cancellation or errors.
- [COR-009] Bound managed cache files during store, reopen, and trim while preserving empty entries
  under a zero-byte payload budget; report current-count/limit errors when pinned or locked files
  prevent satisfying the cap.
- [COR-009] Snapshot and sort LRU eviction candidates once per trim, preserving stable entry/orphan
  tie-breaks and continuing past lock-blocked files without rescanning the whole cache.

- [COR-009] Deterministically verify that overlapping stores from independently opened caches contend on the shared-root mutex and preserve the shared byte budget.

- [COR-009] Query `FILE_CASE_SENSITIVE_INFO.Flags` through `GetFileInformationByHandleEx` when
  pruning Windows case-variant output registrations; if the flag cannot be read, merge only
  spellings the filesystem resolves to the same existing entry and retain uncertain registrations.

- Clamp exposure before contrast as documented and treat zero edge gain as the exact no-edge baseline, with public-API order and halo regressions (`[CNV-004]`).

- Corrected APNG canvas row addressing and the source stride for Adam7 subframes, including separate-default animations (`[IMG-003]`).
- Validate automated evidence references relative to an explicit artifact root, with no-follow regular-file checks for QA-101 package locators ([QA-004]).
- Anchor Windows archive creation to pinned, no-reparse NTFS directory handles rather than following pathname ancestors; retain exclusive creation and add junction and parent-replacement regressions ([QA-004]).
- Documented the `validate --evidence-root` quiescent-tree precondition and its limits: portable POSIX path resolution cannot prevent an ancestor rename from moving a checked directory outside the supplied root ([QA-004]).

- Durable publication-ledger replacement uses a same-directory overwrite rename instead of the Windows PowerShell `File.Replace` null-backup binding; a real filesystem regression runs locally and in CI.
- Redacted complete whitespace-containing and drive-relative paths from diagnostic logs, rejected Windows-trimmed and reserved-device registry/journal path components, compared storage-root and registry-path aliases with Windows ordinal case-insensitive semantics (including final sigma), and bounded explicit restore of oversized settings files ([COR-008]).
- Preserve existing Windows destination DACLs with ACL-preserving replacement; first creation is no-clobber so a concurrent destination is never replaced with the temporary file's inherited ACL ([COR-008]).
- Project-field schema preflight preserves singleton GraphQL argument collections instead of mistaking a valid input object for multiple arguments.
- Preserve ISO-looking JSON text and exact protected ledger timestamp strings through repeated reads and atomic writes; the real filesystem regression now exercises lossless reloads.
- Reject size-consistent empty WebP RIFF containers as malformed encoded data (`[IMG-002]`).
- Distinguish disabled still WebP and animated input from unknown image formats; reject truncated WebP image headers and invalid alpha placement before reporting a capability error (`[IMG-002]`).
- Reject extended still WebP containers whose canvas dimensions disagree with their VP8/VP8L headers before reporting disabled decoding (`[IMG-002]`).
- Ignore reserved WebP header bits as required of readers, while rejecting oversized canvases and animation frames with out-of-canvas or inconsistent image dimensions; WebP decoding remains disabled (`[IMG-002]`).

- Hardened FNT-001 cancellation through parser preflight, glyph description, rasterization, and final sorting; prevented implicit deep clones of budgeted tables, validated legacy cmap format 2 beside Unicode maps, fixed one-pixel edge descriptors, expanded fingerprint invalidation coverage, and documented the checked parser-allocation envelope.
- Bounded in-flight PNG/JPEG cancellation to each 128-byte compressed-input refill, preserving codec errors and releasing reservations without publishing partial frames. Work on the currently buffered compressed input is not preempted (`[IMG-001]`).
- Bound IMG-001 snapshot source reads to 128-byte requests, polling cancellation between completed calls without claiming to interrupt a blocked caller `Read` (`[IMG-001]`).
- Poll IMG-001 cancellation at row boundaries and every 128 pixels during normalization; deterministic wide one-row PNG coverage asserts no frame is published and decoder reservations are released (`[IMG-001]`).
- Poll cancellation inside JPEG marker/entropy fill-byte runs and stop charging the owned PNG snapshot again as codec scratch; bound PNG scratch by row/inflater buffers and the largest non-IDAT chunk buffer, with large ancillary and IDAT regressions (`[IMG-001]`).
- Preflight premultiplied raster channels before allocating normalized output, charge the cancellable validation pass to work budgets, and test cancellation within that pass ([CNV-002]).
- Made `NormalizedRaster` intentionally non-`Clone` to prevent unbudgeted pixel-buffer copies, and clarified that `ascii-media` decoding is outside this PR's scope ([CNV-002]).
- Validate synthetic-control reports against scenario-specific fault/output expectations and configured bounds; reject invalid Unicode during canonical serialization and C1 controls in evidence metadata or sanitized-log reports.
- Harden native/manual evidence inspection and bounded retention with descriptor-relative POSIX access and handle-anchored local NTFS access on Windows; typed manifests hash-check binary evidence without claiming to authenticate execution, and unsupported Windows volumes fail closed. Native handles are closed if conversion to a Python value fails. Documented privacy and concurrent-writer limitations in the [test strategy](docs/quality/test-strategy.md).
- Redact dotted private-field labels and Windows drive-relative paths from sanitized logs and free-text record metadata; document that artifact content still requires human privacy review.
- Reject recognized synthetic reports in native-manual manifest references, including oversized JSON disguised by leading whitespace; matching hashes do not authenticate native execution.
- Reject prefixed synthetic evidence with Unicode-escaped markers regardless of prefix quoting in both manifest and direct-artifact inspection ([QA-004]).
- Visibly escape bidi formatting controls in sanitized evidence metadata and logs before canonical JSON output ([QA-004]).
- Classify streamed JSON primitives across chunk boundaries, rejecting oversized UTF-16 and long-number JSON while preserving numeric-leading and NUL-padded binary artifacts ([QA-004]).
- Reject oversized UTF-16/UTF-32 JSON native evidence, including primitive scalars, before it can bypass the 1 MiB inspection limit ([QA-004]).
- Exercise UTF-32 scalar carry-over across a short 64 KiB stream read, BOM-less LE/BE synthetic JSON detection, and invalid scalar rejection in both byte orders while retaining ordinary-binary controls ([QA-004]).
- Detect UTF-16 LE/BE synthetic markers in oversized native manifest artifacts after non-JSON prefixes, without narrowing the binary artifact size contract ([QA-004]).
- Detect Unicode-escaped synthetic marker keys in oversized UTF-16LE/BE native artifacts after non-JSON prefixes and across 64 KiB stream boundaries ([QA-004]).
- Prune expired POSIX artifacts through a same-filesystem mode-0700 quarantine, verify the moved inode before deletion, and restore replacements with a no-clobber link; serialize cooperating recorder writes and pruning with a persistent advisory lock, while documenting the uncooperative-writer limit ([QA-004]).
- Inject same-directory replacements after the final POSIX pre-move snapshot and verify the replacement is restored, the prune reports incomplete, and normal quiescent archives still meet their retention bound ([QA-004]).
- Route `record --archive` through the persistent POSIX lock used by other archive writes, and assert its inode remains stable across duplicate writer processes ([QA-004]).
- Include completed POSIX archive removals in descriptor-close errors and inject the failure after deletion ([QA-004]).
- Surface Windows archive file-handle close failures during pruning even alongside scan, type, or read errors; preserve the primary failure in the cause chain instead of silently skipping the candidate ([QA-004]).
- Propagate Windows native manifest/artifact handle-close failures through record validation and abort pruning instead of skipping candidates ([QA-004]).
- Preserve completed Windows archive deletions and the primary partial-prune error if directory cleanup also fails, keeping cleanup failures secondary and observable ([QA-004]).
- Include a Windows archive entry deleted before its handle-close failure in partial-prune reports ([QA-004]).
- Surface Windows archive directory-close failures after a successful prune, even inside an unrelated active exception; preserve prune errors as primary when cleanup fails ([QA-004]).
- Sort archive retention by signed modification times so pre-1970 artifacts retain the chronologically newer file ([QA-004]).
- Collect COR-005 output permits under the buffer-pool lock, fallibly reserve for only live permits outside it, then release after unlocking; document the non-nested pool/budget lock order.
- Keep a converted output's budget permit owned by its `FrameLease`, not the pool slot, so generation invalidation cannot uncharge an accessible `ConvertedFrame`; a dropped unacknowledged lease transfers its permit to the quarantined slot.
- Keep the active old-scene COR-005 memory permit borrowed while a transition is staged; abort releases only the candidate charge, while completion releases the old charge once and deactivates the original permit.
- Linearize urgent Stop/revocation publication against the final ordinary FIFO dequeue with an atomic dequeue-commit bit; a pending urgent event wins the commit race (`[COR-005]`).
- Make ordinary `ControlQueue::try_send` use a nonblocking lock and report lock contention separately from a full queue, with a deterministic held-lock regression (`[COR-005]`).
- Reserve the exact CPU cell-storage bytes for converted COR-005 frames and retain the charge with each `ConvertedFrame`, releasing it on errors and drop (`[COR-005]`).
- Correct repository-state documentation to list the merged `ascii-convert` workspace crate without claiming a production application or consumer.
- Preserve queued COR-005 frames when replacement is cancelled during staging, before publication, with public `submit_frame` regression coverage (`[COR-005]`).
- Linearize one-slot replacement cancellation against fill-lease acquisition: cancellation before acquisition restores the prior `Published` frame; after acquisition, copying and publication finish despite cancellation (`[COR-005]`).
- [COR-008] Serialize atomic writes, importer journal transitions, and diagnostic-log rotation by
  storage directory; clean owned interrupted-write temporaries, sync newly created directory
  entries where supported, preserve only schema-valid last-good configs, and redact clipped
  diagnostics plus portable file URIs and network endpoints.
- [COR-008] Re-check normalized root identities after each directory is created; fail closed
  on aliases revealed by dangling-symlink materialization.
- [COR-008] Inject failures at every config/registry atomic-write hook boundary and verify recovery
  yields only complete valid state, cleans owned temporaries, and permits subsequent writes; race
  retained concurrent log records through rotation without loss or corruption.
- [COR-008] Filter nested cursor/window-history keys from both export modes; preserve
  case-preserving canonical paths for directory-lock I/O and enforce owner-only Unix lock files.
- [COR-008] Preserve retained settings-recovery copies across retry attempts by creating
  collision-safe sibling snapshots; verify bytes survive recovery retries after rollback failure.
- [COR-008] Redact extensionless Unicode names and dotfiles beneath recognized local roots in
  portable exports.
- [COR-008] Redact dotted filenames beneath recognized local roots even when their suffixes are
  Unicode or otherwise not ASCII extensions, while preserving harmless version text such as
  `Supported versions v1.0/v2.0`.
- [COR-008] Protect schema downgrade checks for oversized current configs; redact Windows
  drive-relative paths in portable exports and logs; reject colliding install-registry paths.
- [COR-008] Track TOML lexical state during oversized schema checks; redact drive-relative
  paths across Unicode punctuation; reject Windows ordinal case aliases after per-component
  trailing-dot/space normalization while preserving valid Unicode paths.
- [COR-008] Restore prior registry bytes when an update fails at the parent-directory sync
  boundary; expose the write hook for deterministic rollback coverage.
- [COR-008] Bound diagnostic logs to 16 files of at most 16 MiB each and 64 KiB per record; bound
  portable-export traversal and serialized output, reject over-budget exports without partial data,
  and redact single-label host-and-port endpoints such as `buildhost:9000` with trailing sentence,
  angle, or colon punctuation while retaining non-endpoint text.
- [COR-008] Filter portable host/hostname keys at separator, camelCase, and digit boundaries while
  preserving benign substrings; redact home and local paths bounded by Unicode initial/final
  punctuation or selected quote delimiters; reject macOS install-registry aliases using ICU Unicode
  18.0.0 NFD and full case folding.

- [COR-008] Strip app/application-rule fields from portable exports; they remain available only in
  explicitly labeled nonportable local backups.
- COR-009 cache hardening preserves output bytes written after a disk-probe snapshot, captures
  absolute output destinations, resolves case-variant registrations using filesystem semantics,
  atomically publishes marked cache roots, and retains a process-wide shared file lock per pinned
  entry until all its leases are acknowledged, even after cache and lease handles drop.
  Lease acknowledgement remains retryable; retained-byte accounting, OS file locks, and failed-write
  protections remain.
- [COR-009] Bind GPU cache identity to typed GPU-stage uniforms, including color/effect values and pointer, click, and window interaction controls.
- [COR-009] Resolve Windows drive-relative export destinations to stable absolute targets before writer callbacks, preserving publication when a callback changes the process CWD.
- [COR-009] Serialize operations on a shared cache root with a process-local per-root mutex before
  the OS file lock, preserving root accounting and generated-file publication across Windows threads.
- [COR-009] Persist a monotonic generated-file ID high-water mark before file creation, reconcile
  legacy files, and fail closed on damaged initialized or exhausted counter state to prevent
  filename reuse after eviction.
- [COR-009] Sync the managed directory after durably creating the high-water counter and initialization
  marker on platforms that support directory sync, preserving ID evidence across eviction.
- [COR-009] Update existing generated-file ID high-water marks via a synced sibling and
  target-specific replacement, preserving the prior counter on publication failure.
- [COR-009] Stage initial counter bytes in a fully written, synced sibling before no-clobber
  publication; partial-write failures leave no final counter behind.
- [COR-009] Use a synced recoverable backup swap where filesystems cannot replace an existing
  high-water counter name; transactional output publication remains no-clobber on those targets.
- [COR-009] Recover malformed uninitialized high-water counters from live generated IDs; backup
  recovery retains the greatest valid mark and restores it durably, while fallback output
  publication continues to reject existing destinations.
- [COR-009] Sync the marked-cache staging directory before publishing it and sync the root after rename
  on platforms that support directory sync; report either barrier's failure.
- [COR-009] Sync destination directories after transactional output replacement and before registering
  output identities; directory-sync failures return an unregistered transaction error.
- [COR-008] Redact user-qualified home paths in generic portable-export strings, including
  `=`-prefixed values, while preserving tilde text without a path; reject over-limit journal paths
  before cloning and retain the final whole-document size guard.
- [COR-008] Persist canonical TOML settings and reject replacement of malformed or unsupported current
  state without changing its bytes or `.last-good`. Provide explicit validated recovery, restrict
  app-owned directories and persisted files to owner-only Unix permissions, and redact machine-local
  paths after colon delimiters.
- [COR-008] Reject TOML inputs above the 8 MiB configuration limit before copying them for parsing;
  preserve `DocumentTooLarge` for oversized input.
- [COR-008] Reject nested cursor and window-geometry history keys in local settings before
  saving or rotating last-good.
- [COR-008] Fail closed when recovery compares versioned settings with a versionless last-good file.
- [COR-008] Require settings saves to compare the observed current bytes or absence under the
  directory lock; stale writes return a typed conflict before current or last-good mutation.
- [COR-008] Acquire the destination directory lock before reading current and last-good settings,
  holding it through revision comparison, validation, and replacement so recovery serializes with
  competing writers; stale restores leave current settings and last-good unchanged.
- [COR-008] Reject recursive history-key paths in last-good recovery, including nested and dotted
  names such as `cursor.history`, without changing current settings or backup bytes.
- [COR-008] Reject duplicate package identifiers in persisted install-registry JSON during load and
  save validation, preserving the original bytes on either rejection.
- [COR-008] Roll back restored settings after parent-directory sync failure, preserving pre-recovery
  current and last-good bytes; report rollback failures explicitly and cover the public recovery
  sync hook with a deterministic byte-preservation regression.
- [COR-008] Redact generic portable-export strings containing embedded POSIX or Windows relative
  file paths while preserving harmless prose and slash-separated text; add public export coverage.
- [COR-008] Retain the pre-recovery settings copy when rollback rename fails and expose its path in a
  typed error; deterministic public fault injection verifies the copy remains recoverable.
- [COR-008] Redact extensionless relative paths beneath recognized local directories in generic
  portable-export strings while preserving ordinary slash prose; add embedded path coverage.
- [COR-008] Add serialized atomic registry read-modify-write updates so concurrent callers preserve
  independent package changes; retain full replacement for explicit save operations.
- Assign checked, non-reused process-unique identities to public COR-005 frame descriptors so same-generation metadata from different pools cannot alias; add deterministic public-path regression coverage ([COR-005]).
- Replace deprecated `AtomicU64::fetch_update` with `try_update` for COR-005 pool identities, preserving checked non-wrapping allocation and relaxed ordering (`[COR-005]`).
- Reserve normalized output under a caller-shared RAII owner until each raster drops; keep `Budget` allocation-free and limited to per-operation input-plus-output peak accounting ([CNV-002]).
- Size density grids from the selected custom-crop geometry, retain normalized profile warnings in detailed conversion results, and preflight and cancellably initialize bounded quality-patch storage ([CNV-001]).
- Charge premultiplied validation and readable input extent to density-conversion work and simultaneous-memory budgets; cancel before quality-patch buffer reservations and reject sRGB8-indistinguishable foreground/background colors ([CNV-001]).
- Include final frame cell validation in density work ceilings, preserve typed unsupported pixel-format errors through preflight, and poll cancellation before reserving output cells ([CNV-001]).
- Preserve orientation error precedence for unsupported-depth density inputs while rejecting validly oriented unsupported sample depths before stride calculations ([CNV-001]).
- Preflight unsupported alpha layouts and HDR/wide-gamut metadata before density sampling geometry, work, and stride checks ([CNV-001]).
- Explain unsupported raster color profiles in the core error display so the convenience density API directs callers to supply SDR sRGB instead of reporting only generic unsupported input ([CNV-001]).
- Account for local f64 coordinate precision when checking mapped crop edges, while rejecting extents that are collapsed beyond a conservative fraction of their size (`[CNV-001]`).
- Reject contain transforms when f64 rounding cannot preserve centered letterbox margins at extreme destination sizes (`#294`).
- Normalize box-sampling overlap per axis before combining weights, allowing valid subnormal footprints without requiring representable absolute 2D area (`[CNV-001]`).
- Keep Box subinterval starts and positive spans separate while measuring overlaps relative to integer source-pixel origins, preserving narrow quality patches at large or fractional source origins ([CNV-001]).
- Reject uninspectable long-integer JSON in direct native evidence instead of treating it as non-JSON text ([QA-004]).
- Bound aggregate QA-004 prune verification reads to 256 MiB across candidate records, native manifests, referenced artifacts, and Windows rereads; report over-budget scans as errors before deletion or successful counts ([QA-004]).
- Scan fixed synthetic markers across UTF-8, UTF-16LE/BE, and UTF-32LE/BE independently of JSON classification, including escaped markers in oversized non-ASCII-prefixed artifacts ([QA-004]).
- Preflight Windows candidate snapshots and bound each delete/retained-entry reread to its precharged scan-time file size; fail closed on changed entries and report later partial pruning as incomplete within the 256 MiB aggregate cap ([QA-004]).
- Prefer the 1 MiB error for oversized JSON that also contains synthetic markers while continuing to reject markers in non-JSON evidence; assert Windows preflight mutations as incomplete pruning rather than stale retention ([QA-004]).
- Reject oversized BOM-less UTF-16BE JSON strings whose first content character is non-ASCII, including supplementary-plane scalars, before native-manifest binary acceptance ([QA-004]).
- Scan synthetic markers at every byte alignment for UTF-16/32 content and recheck POSIX native evidence directory-entry identity after streaming ([QA-004]).
- Add CNV-003 regressions for exact-boundary sampling geometry, sampling-configuration identity, padded strides, crop mapping, patch budgets, 64-wide extreme/collapsed crops, and public cancellation conversion ([CNV-003]).
- Add an in-flight quality-patch cancellation regression confirming normalized-raster reservation release after sampling begins ([CNV-003]).
- Restrict collapsed Box-sampling scans to each sample's orthogonal source footprint, preserving area coverage without traversing unrelated crop rows ([CNV-003]).
