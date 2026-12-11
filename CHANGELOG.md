# Changelog

All notable changes to this repository will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and future releases will follow [VERSIONING.md](VERSIONING.md) and [docs/release-process.md](docs/release-process.md).

## [Unreleased]

**Repository status:** Design specification, repository-infrastructure baseline, and full `356`-issue planning backlog published on GitHub Project 4 (`278` in `Astraive/asciiwall`, `78` in `Astraive/asciiwall-library`). The Rust workspace contains portable `ascii-core` contracts, bounded `ascii-runtime` handoff and resource-ownership contracts, `ascii-convert` glyph-table and image-processing implementations, `ascii-media` PNG/JPEG decoding, the bounded `ascii-scene` SCN-001 contract, and a headless CLI that converts local images to `.txt`/`.ans` through the shared exporter. PNG output, structural/source-color matching, and settings loading remain unavailable. **No published release tag exists yet.**

### Added

- Added a bounded, read-only Windows desktop hierarchy probe in `ascii-platform`. The feasibility report records the failed clear-color attempt without promoting Windows support ([WND-001](tests/platform/host-probe.md)).
- Defined the portable WPH-001 v1.2 capability, event, fallback and surface-lease contract with bounded reconciliation, canonical host health and generation-checked retirement. No production host or platform support claim is added.
- Added generation-checked coordinate transforms, bounded event ordering, clock mapping, and stale-input policies to `ascii-core` ([COR-007](docs/architecture/event-model-and-coordinate-spaces.md)).
- Added `ascii-render`, a bounded wgpu presenter for host-owned targets with packed cell records, an engine glyph atlas, baseline background/glyph draws, and a static-frame cache ([RND-001](docs/engine/gpu-rendering.md)). This is not a native wallpaper host or support claim.
- Headless `asciiwall convert` argument, format-conflict, overwrite, stdout/JSON validation, terminal-safe diagnostics, bounded explicit-font loading with no implicit font selection, and no-clobber file publication. Density-mode `.txt`/`.ans` requests use the shared PNG/JPEG decoder, density matcher, and terminal-safe exporter; ANSI output now exposes the shared ANSI16, ANSI256, and truecolor palette policies through `--ansi-palette` (truecolor remains the default). PNG rendering, structural matching, source-color conversion, and settings loading remain explicit capability errors (`[CLI-001]`).
- Added ANSI density foreground/background customization with sRGB hex `--foreground` and `--background` options; monochrome matching and text output defaults remain unchanged (`[CLI-001]`).
- Added bounded, headless `.txt` and `.ans` serialization to `ascii-render`, with strict glyph checks, LF-terminated rows, ANSI16/256/truecolor SGR, linear-light alpha compositing, nearest-palette selection, and all-or-error output ([VID-010](docs/engine/pre-rendering-and-export.md#terminal-safety)).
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
- COR-009 content cache identities for conversion, video, and GPU-derived results; source-observation revalidation, byte-budget LRU eviction with explicit resource leases, shared-root accounting and serialized store publication, disk-space reservations, and loss-safe transactional output with recoverable partial artifacts.
- Added `ascii-core` package, assignment, and local monitor identities; immutable package-release and assignment-binding conflicts; generation-stale-result guards; and a fixed v1 package-release wire descriptor with exact golden and rejection vectors ([COR-002]).
- Bounded `ascii-convert` glyph tables with measured cell-clipped masks, descriptors, deterministic fingerprints, and typed font-validation failures ([FNT-001](docs/engine/glyph-matching-and-fonts.md)).
- Restricted FNT-001 glyph-table construction to the privately stored `GlyphRepertoire` validated against printable ASCII, block elements, and Braille, with regression coverage for unsupported Unicode scalars.
- Added `ascii-media` PNG/JPEG decoding with content sniffing, strict PNG/JPEG validation, normalized owned RGB/RGBA frames, EXIF orientation, explicit color-capability errors, cancellation, and operation/shared-resource preflight budgets (`[IMG-001]`).
- Explicit `ascii-convert` sRGB/linear-light normalization, opaque-background compositing, alpha-preserving transparent-layer source-over, profile warnings, and typed HDR rejection ([CNV-002](docs/engine/color-and-image-processing.md)).
- Added named strict-cell presets for printable ASCII/space, Unicode blocks, Braille, and their union, plus deterministic scalar-specific validation, fixed-cell metric classification, and matcher-identical single-glyph previews ([font contract](docs/engine/glyph-matching-and-fonts.md)). Native/editor integration remains pending.
- Added a bounded ASCII clip v1 reader with glyph-table, header, frame-index, payload-range, CRC-32, glyph-index, and decoded-memory validation. It accepts mandatory uncompressed complete frames and rejects optional codecs not enabled by v1 flags ([FNT-002](docs/engine/ascii-clip-format.md)).
- Bounded `ascii-runtime` handoff queues, buffer leases, completion acknowledgements, and shared concurrency/memory budgets ([COR-005](docs/architecture/resource-ownership-and-shutdown.md)).
- Added COR-008 storage support for platform-specific roots, a versioned atomic JSON install registry, schema-validated configuration with last-good recovery, importer transaction journaling, bounded redacted diagnostics, and privacy-filtered portable exports, with focused storage transaction tests.
- Added a process-local `RasterToAsciiConsumer` that receives the bounded handoff, copies into construction-time budgeted scratch outside conversion, validates descriptor-derived raster/frame metadata, and invokes `ascii-convert`; the returned wrapper retains its acknowledged lease/output permit until dropped, including across generation invalidation. This does not add a native mapping, production transport or decoder owner, crash/disconnect recovery, or GPU/device completion.
- Added the first-party `ascii-scene` SCN-001 contract: validated typed parameters and descriptor limits, a sealed executable generator trait with generic `SceneRuntime`, SplitMix64 node/effect streams, bounded Q16.16 simulation, reusable character buffers, capability-filtered snapshots, deterministic normalized-pointer attraction and recorded-event replay, aggregate resource reservations, and exact-step export with explicit idle fallback. No CFG/PKG schema, application UI, wallpaper, thumbnail, or native consumer is added.

### Changed

- Tie CLI normalized-raster retention to its configured raster-byte ceiling through one explicit shared owner per conversion request ([CLI-001]).
- Emit path-sanitized decode progress under `--verbose` and report handle-detected reparse or cross-volume paths as offline usage errors before destination inspection ([CLI-001]).
- Hardened portable handoff ownership: live completion tokens own a strong pool handle without slot-to-pool self-pinning; unacknowledged slots stay quarantined while any pool handle remains and until generation invalidation, while dropping the last handle releases pool memory and output permits. Dropped leases reclaim only after acknowledgement; one-slot freshness replacement validates before eviction; Stop now takes priority over repeated revocation; existing transition charges transfer without double counting. CPU handoff, slot writes, raster validation, and pixel callbacks now hold shared work permits, while each live output lease owns its permit directly until lease release/drop even if generation invalidation severs the slot. Focused regressions also race concurrent lease drop with completion acknowledgement and sustain concurrent revocation traffic while Stop is pending. Native OS/GPU transport remains unimplemented and is not claimed.

- Recorded the remaining COR-005 integration blocker: the process-local consumer is not a production transport owner or decoder/transition caller. Native mapping and transport ownership, producer-crash/disconnect recovery, production permit wiring, and GPU/device-completion evidence remain prerequisites; issue `#73` stays open.

- Repaired relative Markdown navigation across existing original root documentation entrypoints (`c321475`, committed after PR `#1` and prior to `[PRJ-004]`).
- Updated Project 4 registries and audit semantics for layout-specific grouping (`BOARD_LAYOUT` `verticalGroupByFields` columns / `groupByFields` swimlanes; 17 `TABLE_LAYOUT` views with one `group_by`, UI-only `slice_by`, and two ordered sorts). Configured and saved all table views in the authenticated Orca browser, reloaded all 18 views, verified native axes/sorts against GraphQL, and recorded UI slice reads plus screenshots under external `../.issues/reports/project-view-ui-verification.json`.
- Documented the PowerShell 7.5+ minimum requirement (`ConvertFrom-Json -DateKind String`) for `scripts/publish-issues.ps1` in [docs/backlog-publication.md](docs/backlog-publication.md).

### Fixed

- CLI-001 gives existing-output conflicts precedence over charset validation, identifies the parsed command, avoids echoing supplied parser values/paths, opens Unix font paths nonblocking and validates opened handles, and rejects Windows pipe handles and device/volume namespaces using requested and resolved paths while preserving regular-file symlinks and extended-length filesystem paths.
- CLI-001 prioritizes existing-output conflicts over format and charset validation and constrains CLI diagnostics to static messages, preventing request paths, hosts, and option values from being disclosed. Missing font input never selects a default; structural/source-color matching and PNG export fail closed.
- CLI-001 validates charsets through the shared strict-cell repertoire, loads only an explicitly selected bounded font, and uses shared bounded decoder, density, and text/ANSI export providers. Static diagnostics do not disclose input paths or glyph metadata, and failed or cancelled conversions preserve an existing output.
- CLI-001 normalizes invalid strict-cell repertoire errors to malformed configuration before font I/O while preserving typed glyph diagnostics from font measurement ([CLI-001]).
- Map only final no-clobber destination collisions to `cli.usage` (exit `2`); staging and artifact I/O failures remain `cli.io`, including `AlreadyExists` errors (`[CLI-001]`).
- Recognize `ENOTSUP` as unsupported POSIX no-clobber publication, including macOS's distinct errno, with a macOS-only regression (`[CLI-001]`).
- Check cancellation before publishing stdout artwork, and propagate success-status JSON serialization, newline-writing, and flush failures (`[CLI-001]`).
- Avoid appending an error JSON response when CLI success-status output fails ([CLI-001]).
- Strengthen CLI-001's status-write regression to verify the published artifact survives a partially written success response without a duplicate error response (`[CLI-001]`).
- Clarify that `--config` settings loading is unavailable in this build and valid conversion requests using it fail with capability error `4` (`[CLI-001]`).
- Reject raw Windows UNC spellings, mapped remote-drive roots, and non-volume device namespaces for source, font, output, and config before destination validation; resolve relative paths against the current/per-drive directory without canonicalizing filesystem components and retain the slash/backslash UNC fast path ([CLI-001]).
- Pin each Windows root handle before provider/filesystem classification, verify its 64-bit volume identity on relative input/output handles, reject reparse traversal, and read already-opened image/font files; stage and publish through the pinned destination directory. The focused native NT/Win32 API layer is required because `std` does not expose directory-relative opens, remote-provider checks, or handle-relative rename; no dependency is added. Add a deterministic remap-identity mismatch regression and a public-convert junction-swap regression.
- Clarify Windows offline path-rejection diagnostics that storage providers may still perform network I/O after conservative path checks; add a process regression for the warning (`[CLI-001]`).
- Keep Windows directory opens handle-relative and no-follow while omitting the undocumented `FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT` combination; verify directory type, reparse status, and pinned volume on the returned handle. Preserve NTSTATUS plus Win32 mapping in typed internal failures, use verified direct-local NTFS roots for Windows offline regressions, create output staging in a private same-volume child directory and publish via native `NtSetInformationFile(FileRenameInformation)` through the pinned target handle, open inputs without `FILE_SHARE_DELETE`, and release the image handle after decoding so same-path overwrite remains possible (`[CLI-001]`).
- Route both default and `--offline` Windows file publication through handle-relative staging with protected owner-only DACLs applied at creation, preventing parent ACEs from exposing staged bytes. Atomic overwrite publishes that owner-only policy rather than the prior destination DACL; ACL setup failures leave the original untouched. Add NTFS regressions for both publication modes under permissive parent ACLs and protected destination overwrites ([CLI-001]).
- Classify Windows offline roots with handle-bound `FILE_FS_DEVICE_INFORMATION`, rejecting remote device characteristics instead of inferring locality from a device-path spelling; add a successful public `--offline` conversion regression with local NTFS source, font, and destination ([CLI-001]).
- Fail closed for POSIX `--offline` before filesystem path validation or file access because path lookup can contact network-backed mounts and no pre-open locality check is available. Normal POSIX publication pins its resolved parent; Linux no-clobber uses dirfd-relative `renameat2(RENAME_NOREPLACE)`, not `linkat(AT_EMPTY_PATH)`, while macOS/FreeBSD use `linkat` and require hard-link support. Normal mount resolution is not an offline boundary; POSIX overwrite replaces the destination leaf and may fail on a mount point. Unsupported publication fails without changing the destination; post-commit link cleanup may leave an extra hidden link, and same-effective-user hostile writers are outside the protection guarantee (`[CLI-001]`).
- Map FNT-002 typed missing-requested-glyph and multi-cell failures to stable, glyph-safe CLI validation diagnostics, with a process-level JSON regression ([CLI-001]).
- Unlink private Windows staging files and directories at cleanup on filesystems supporting extended disposition, even if another handle remains open ([CLI-001]).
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

- Durable publication-ledger replacement uses a same-directory overwrite rename instead of the Windows PowerShell `File.Replace` null-backup binding; a real filesystem regression runs locally and in CI.
- Redacted complete whitespace-containing and drive-relative paths from diagnostic logs, rejected Windows-trimmed and reserved-device registry/journal path components, compared storage-root and registry-path aliases with Windows ordinal case-insensitive semantics (including final sigma), and bounded explicit restore of oversized settings files ([COR-008]).
- Preserve existing Windows destination DACLs with ACL-preserving replacement; first creation is no-clobber so a concurrent destination is never replaced with the temporary file's inherited ACL ([COR-008]).
- Project-field schema preflight preserves singleton GraphQL argument collections instead of mistaking a valid input object for multiple arguments.
- Preserve ISO-looking JSON text and exact protected ledger timestamp strings through repeated reads and atomic writes; the real filesystem regression now exercises lossless reloads.
- Hardened FNT-001 cancellation through parser preflight, glyph description, rasterization, and final sorting; prevented implicit deep clones of budgeted tables, validated legacy cmap format 2 beside Unicode maps, fixed one-pixel edge descriptors, expanded fingerprint invalidation coverage, and documented the checked parser-allocation envelope.
- Bounded in-flight PNG/JPEG cancellation to each 128-byte compressed-input refill, preserving codec errors and releasing reservations without publishing partial frames. Work on the currently buffered compressed input is not preempted (`[IMG-001]`).
- Bound IMG-001 snapshot source reads to 128-byte requests, polling cancellation between completed calls without claiming to interrupt a blocked caller `Read` (`[IMG-001]`).
- Poll IMG-001 cancellation at row boundaries and every 128 pixels during normalization; deterministic wide one-row PNG coverage asserts no frame is published and decoder reservations are released (`[IMG-001]`).
- Poll cancellation inside JPEG marker/entropy fill-byte runs and stop charging the owned PNG snapshot again as codec scratch; bound PNG scratch by row/inflater buffers and the largest non-IDAT chunk buffer, with large ancillary and IDAT regressions (`[IMG-001]`).
- Preflight premultiplied raster channels before allocating normalized output, charge the cancellable validation pass to work budgets, and test cancellation within that pass ([CNV-002]).
- Made `NormalizedRaster` intentionally non-`Clone` to prevent unbudgeted pixel-buffer copies, and clarified that `ascii-media` decoding is outside this PR's scope ([CNV-002]).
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
