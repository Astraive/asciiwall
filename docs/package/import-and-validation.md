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

## Parser and media validation

Bound JSON before parsing; reject duplicate keys and excessive nesting. Validate manifest and scene schema, then semantic graph and asset references. Fonts and media are untrusted binary parsers. Decode dimensions before allocating where possible, enforce total decoded limits, and use isolated workers with timeout/resource restrictions. The image crate's limits have implementation considerations; do not treat one decoder flag as a universal sandbox. [S28](../research/source-register.md#s28)

FFmpeg can access protocols and nested resources. Restrict demuxers/protocols to the supported local feature set, pass approved handles/custom I/O, and prevent arbitrary local path traversal by nested playlists. A `file` protocol allowlist alone does not stop reading other local files. [S32](../research/source-register.md#s32)

No thumbnail decoding should happen in the main UI process before trust checks. Missing previews can be generated by the restricted engine after validation.

## User experience

The pre-import panel shows name, claimed author, source kind, size, license, required/optional capabilities, compatibility, and trust status. Unsigned local packages are allowed after safety validation; they are labelled unverified, not automatically malicious.

Conflicting ID/version with a different hash is a conflict, not a silent replacement. Permit storing a separately identified local variant after confirmation. Same bytes imported twice should deduplicate without re-decoding everything.

## Failure handling

Return a stable error code, safe field/path location, and actionable description. Do not echo arbitrary embedded HTML into the UI. On cancel, revoke worker handles, remove staging, keep existing assignments untouched, and avoid partial library indexing.

Proposed negative cases are listed in [test vectors](examples-and-test-vectors.md); they are not claims that a native importer has already been implemented.
