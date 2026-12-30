# Secure import and validation pipeline

## Staged workflow

Acquire a user-selected local archive or explicitly approved download; verify outer size/hash when supplied; inspect central directory and manifest without trusting them; validate metadata/compatibility; extract into a new private staging directory; stream-check every entry; validate decoded resources in restricted workers; commit an immutable package; then offer Apply separately.

Do not overwrite an existing package tree in place. Use content-addressed staging and a final atomic move. A crash or cancel leaves no half-installed active package. Clean abandoned staging directories only after verifying they belong to the app.

## Archive attacks

Reject absolute paths, traversal, backslashes, drive letters, UNC paths, alternate data streams, reserved names, duplicate entries, case collisions, ambiguous Unicode encodings, symlinks, hard links, devices, and encrypted/multipart archives. Do not trust only the central-directory sizes; local records and streamed bytes must agree with policy.

### Implemented transport inspection (PKG-005)

`ascii_package::inspect_archive` (`crates/ascii-package/src/archive.rs`) implements the preflight half of this section. It reads only the end record, central directory and local headers, never inflates data and never creates a path from archive content, and returns an `ArchivePlan` for the streaming extractor. The accepted shape is exactly `local records + central directory + end record`: no prepended or trailing bytes, gaps, overlaps, archive or entry comments, ZIP64, data descriptors, multi-volume markers, unicode-name or encryption extra fields. Only Store and Deflate are admitted; link, device and special-file attribute bits are refused; central and local filename, flags, method, CRC and sizes must agree; paths follow the portable policy and are rejected, never normalized; duplicate, case-equivalent and file/directory prefix collisions are refused; entries cap at 4096, the archive at 1 GiB, declared expanded bytes at 2 GiB, with per-class caps for manifest, fonts and previews. Failures carry stable `archive.*` codes and a sanitized location of at most 80 printable ASCII characters.

Limitations: sizes and CRCs in the plan are claims. The extractor must enforce actual-output counters against them, verify CRC, and repeat the nested-archive/executable magic sniff on inflated Deflate output (inspection sniffs Stored data only, using at most eight bytes per record). Hard-link semantics do not exist in ZIP and are covered by the link and special-file attribute checks. Only Windows and portable behavior is evidenced; macOS and Linux runs are deferred.

### Implemented staged extraction (PKG-006)

`ascii_package::extract_archive` (`crates/ascii-package/src/extract.rs`, `staging.rs`) consumes only the `ArchivePlan` from `inspect_archive` and writes into a fresh `<library root>/.staging/<id>` directory with an adjacent ownership marker (`<id>.owner`); it never extracts to a caller-chosen directory. The result (`StagedPackage`) exposes an inventory (path, size, CRC-32, SHA-256 of the bytes actually written), the SHA-256 of the external archive and the confinement level, not an extraction path.

Streaming: fixed 64 KiB buffers regardless of claimed sizes; every output byte is counted before it is written against the total (2 GiB), per-role caps (manifest 1 MiB, `scene.json` 4 MiB, `fonts/` 16 MiB, `previews/` 8 MiB, ordinary asset 1 GiB), the declared size and the entry cap; the actual CRC-32 must match the header, deflate streams must end exactly at the record boundary, and the first bytes of actual output are re-sniffed for nested archives and executables. Cancellation, a wall-time limit and an optional staging byte quota (`DiskFull`) are checked every chunk. Any failure removes only the verified app-owned staging tree and leaves installed content untouched; `cleanup_abandoned_staging` removes only trees whose marker content matches, and removes links without following them.

Confinement (recorded evidence, Windows 11 10.0.26300 x64): every created directory is opened with `FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS` and a share mode without `FILE_SHARE_DELETE`, verified to be a plain directory (not a junction or symlink) and held until the staging dir is dropped, so the component and its ancestors cannot be renamed, removed or replaced during the import; files are created with `create_new` plus `FILE_FLAG_OPEN_REPARSE_POINT`. This is handle pinning, not handle-relative `NtCreateFile`; `Confinement::PinnedHandles` names it. On other platforms the same code runs with component checks and exclusive creation only and reports `Confinement::TrustedInputOnly`; it must not be described as race-safe there (macOS/Linux deferred). Tests (`cargo test -p ascii-package --test archive_import extraction_limits staging_races`) plant junctions, race a thread that renames/removes/junctions components, and assert the external sentinel directory is byte-identical afterwards.

Create files using exclusive/no-follow operations relative to a trusted private directory. Validate each path component and avoid filesystem races through attacker-controlled junctions or links. Recheck actual final locations where the platform lacks equivalent safe relative-opening primitives. Never extract to a user-selected arbitrary directory during import.

Set counters for compressed bytes, expanded bytes, entries, individual size, CPU time, and nesting. Large compression ratios are suspicious, but ratio alone is not the security boundary; hard actual-output limits and cancellation are. ZIP helper methods are building blocks, not a complete package policy. [S35](../research/source-register.md#s35)

### Implemented immutable commit (PKG-008)

`ascii_package::import_archive(input, &LibraryRoot, &CancelToken) -> Result<ImportReceipt, ImportError>` (`crates/ascii-package/src/install.rs`; `import_archive_detailed` adds `ImportOptions` and reports `Installed` or `Deduplicated`; `preview_archive` returns the safe pre-import `PackageMetadata` and installs nothing) composes: outer SHA-256 of the complete archive (never stored in the manifest), preflight, private staging with streamed integrity, manifest and scene validation, restricted-resource validation (PKG-007), then the commit. Phase trace in the receipt: `preflight, digest, stage, manifest, scene (scene sources only), resources, commit`. No network access occurs; the only source is the caller's `ReadSeek`.

Layout: `<library>/packages/<archive sha256>/` holds the extracted bytes plus `ASCIIWALL-RECEIPT.json` (upper-case, so no portable package path can collide with it). The receipt is written inside staging, so the single atomic directory rename `.staging/<id>` to `packages/<sha256>` makes tree and receipt visible together. The rename never replaces a non-empty directory.

Linearization point: that rename, performed under an OS-backed commit lock (`.locks/commit.lock`). Windows deletes the lock file on close; other platforms retain the empty file and the OS releases its lock when the process exits. Any cancellation, disk-full, I/O or rename failure before the rename removes only the verified owned staging tree and installs nothing. After the rename the import is committed: later cancellation or index-handoff failure cannot fail it and the caller gets the committed receipt. Assignments are never read or changed; Apply is a separate WPH-002 transaction.

Identity: same ID, version and hash deduplicates after `verify_installed` re-hashes every inventoried file against the receipt (an edited, truncated or extended tree is `import.installed_corrupt`, never trusted and never replaced). Same ID and version with another hash is `import.identity_conflict` and leaves the prior bytes untouched; a local variant must first be re-identified with a new ID or version (a confirmation flow for that is not implemented). Distinct versions coexist. Concurrent identical imports produce one `Installed` and equivalent receipts for the rest; concurrent conflicting identities produce one winner and conflicts.

Receipt to index: the receipt carries the pin (`id`, `version`, `archive_sha256`), the library-relative location, inventory, trust (`unverified` only: claimed authors are labelled "Claimed author (unverified)", never a verified publisher) and a compatibility summary that is evaluated only when `ImportOptions::host` is supplied. LIBAPP-001 hands it to `Library::install_receipt`; the call must be idempotent, keyed by the pin. `recover_library` after a crash reports committed trees (to rebuild the index), reports damaged trees without touching them, and removes only abandoned staging with a valid ownership marker.

Limitations: scene validation covers structure, graph, source references and declared features but not settings-registry or feed policy (supplied by later callers); `InProcessDecoder` reports reduced isolation (the restricted worker process below reports what its recorded evidence proves); the commit lock coordinates processes through the OS file but is exercised in tests only within one process; macOS/Linux behavior is deferred. Evidence: `cargo test -p ascii-package --test archive_import import_transaction commit_recovery`.

## Parser and media validation

Bound JSON before parsing; reject duplicate keys and excessive nesting. Validate manifest and scene schema, then semantic graph and asset references. Fonts and media are untrusted binary parsers. Decode dimensions before allocating where possible, enforce total decoded limits, and use isolated workers with timeout/resource restrictions. The image crate's limits have implementation considerations; do not treat one decoder flag as a universal sandbox. [S28](../research/source-register.md#s28)

### Scene programs and authoring inputs (SDK-010)

Scene 1.4 documents go through the program verifier and the grid-independent budget preflight in staging. A rejected program is `import.program`: the message names the program and the failing check, the location is the JSON pointer of the failing op, nothing is installed and the current wallpaper is unchanged. Other scene failures stay `import.scene`. TypeScript and CSS sources, `src/` and scene source maps are build inputs: manifest validation rejects them as asset paths, and staging rejects any JSON or text asset whose first bytes are a source map, whatever its name. `crates/ascii-package/tests/program_packages.rs` covers both through `Library::import_archive` with the restricted worker process.

### Implemented restricted worker process (PKG-007)

`ascii_package::ProcessResourceWorker` (`crates/ascii-package/src/worker_process.rs`) is the `ResourceWorker` that front ends use when `ascii-resource-worker.exe` is installed beside them (`default_resource_worker()`; otherwise the bounded `InProcessDecoder` validates trusted local input only). The CLI `package import`/`library download` and the desktop package handler use it.

- **One process per resource.** The controller writes one request frame (`worker_protocol`: magic, version, content kind, roles, every budget, payload length, then the bytes; no package path, file name or label) to the worker's standard input. It reads one fixed-format reply of at most 64 bytes from standard output. Both sides parse strictly: exact lengths, known tags, no trailing bytes. The worker runs `InProcessDecoder` in its own process, opens no file and takes no arguments.
- **Windows launch.**
  - An AppContainer token with no capabilities, using the SEC-005 media-worker profile, which is provisioned only if a launch reports it missing.
  - A Job Object with kill-on-close, one active process, per-process and per-job committed-memory limits (1 GiB default), a 20 s CPU-time limit, die-on-unhandled-exception, and every UI restriction.
  - `PROCESS_CREATION_CHILD_PROCESS_RESTRICTED`, an inheritance list of exactly the two pipe ends, a minimal environment, the system directory as working directory, and `CREATE_NO_WINDOW`.
  - The worker is a GUI-subsystem binary, because a console child fails console initialization inside the AppContainer.
- **Bounded failure.** The controller terminates the job on its 30 s wall clock or when the request is cancelled, and reads output without blocking, killing the worker past the cap. A crash, timeout or malformed reply becomes the typed `WorkerFailure::Crashed`, `TimedOut` or `MalformedReply`, which map to `WorkerCrashed`, `WorkerTimedOut` and `WorkerMalformedReply`. Every successful reply is still re-validated by the orchestrator.
- **Isolation is evidence-based.** `isolation()` is `ConfinementEvidence::isolation_state()` for the AppContainer tuple and never more than reduced isolation for a plain child process. Production attaches no evidence yet, so it reports reduced isolation and untrusted community input stays refused.
- **Evidence (Windows 11 Home 10.0.26300 x64, unelevated).** `cargo test -p ascii-package --test import_resources process_worker -- --nocapture`. The probe binary is launched through the same launcher. Outcomes:
  - Contained: unrelated file read and write (Win32 5), nested directory listing, child process creation, and memory commit past the job limit.
  - Inconclusive: loopback connect timed out and DNS returned 11001, so network denial is not proven.
  - Fault tests: crash, hang (wall clock), CPU spin (job CPU limit), garbage, an output flood and cancellation all fail bounded.
- **Not covered.** WebM still needs the FFmpeg worker and reports `CodecUnavailable`. CPU-exhaustion and inherited-handle checks are not part of the probe's recorded evidence. macOS and Linux use a plain child process with no confinement claim (deferred).

FFmpeg can access protocols and nested resources. Restrict demuxers/protocols to the supported local feature set, pass approved handles/custom I/O, and prevent arbitrary local path traversal by nested playlists. A `file` protocol allowlist alone does not stop reading other local files. [S32](../research/source-register.md#s32)

No thumbnail decoding should happen in the main UI process before trust checks. Missing previews can be generated by the restricted engine after validation.

## User experience

The pre-import panel shows name, claimed author, source kind, size, license, required/optional capabilities, compatibility, and trust status. Unsigned local packages are allowed after safety validation; they are labelled unverified, not automatically malicious.

Conflicting ID/version with a different hash is a conflict, not a silent replacement. Permit storing a separately identified local variant after confirmation. Same bytes imported twice should deduplicate without re-decoding everything.

## Failure handling

Return a stable error code, safe field/path location, and actionable description. Do not echo arbitrary embedded HTML into the UI. On cancel, revoke worker handles, remove staging, keep existing assignments untouched, and avoid partial library indexing.

Proposed negative cases are listed in [test vectors](examples-and-test-vectors.md); they are not claims that a native importer has already been implemented.
