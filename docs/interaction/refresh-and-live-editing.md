# Refresh semantics and live customization

## Five explicit operations

| Operation | Meaning | Does not mean |
|---|---|---|
| Redraw | Present current state again | Re-decode media or reset time |
| Reload source | Re-read changed local media/scene after validation | Reattach the desktop window |
| Restart scene | Reset seed/time/history according to user policy | Re-import package or clear library |
| Reattach desktop | Rebuild lost native host/surface relationship | Destroy all settings |
| Rescan library | Discover local package metadata changes | Download a remote catalog automatically |

Expose these through named UI actions and `asciiwall refresh --scope ...`. Windows Explorer's desktop Refresh action is not a universal cross-platform event that AsciiWall can depend on intercepting. Treat shell invalidation as a host-health issue, not a hidden command binding.

## Live editing pipeline

Classify each setting by its invalidation cost: uniform-only, scene-state, conversion, glyph-atlas, source-decoder, surface-recreate, or controller-restart. Changes are validated first and debounced where expensive. Uniform color adjustments may update immediately; font/grid changes prepare replacement resources before swapping.

Every asynchronous job carries an assignment generation and settings fingerprint. Discard completions from older generations. A delayed conversion must never overwrite a newer color/charset choice. Cancel expensive work cooperatively and isolate decoders that cannot cancel promptly.

## Watching local files

Watch only user-selected files or managed library roots. Events can be duplicated, coalesced, or describe a file mid-write. Debounce, verify stable readable bytes, hash, validate, and then atomically replace the active source. Keep the last valid frame if the new file is truncated or temporarily inaccessible.

Do not follow a file-watch event into arbitrary newly referenced paths. Packaged assets are immutable after import; changing a source recipe creates a new package build, not an invisible mutation of a trusted package hash.

## Editor transactions

Maintain a draft separate from the active assignment. Undo/redo changes the draft, not global safety permissions. Auto-preview is optional and bounded. Apply commits validated effective settings; Cancel returns to the saved assignment. A crash must not convert an unfinished slider drag into permanent configuration corruption.

Offer reset-current-control, reset-section, reset-preset-overrides, and factory-reset as distinct actions. Factory reset requires confirmation and does not delete user source media or exported artwork. Cache clear removes derived data only.

Status (UIX-002): the portable `EditorModel` implements the draft, undo, revert, cancel and reset behavior above and is tested against the WPH-002 transaction; see [editor implementation status](../ui/editor-and-preview.md#implementation-status-uix-002). Auto-preview pacing and crash recovery of an in-progress slider drag are not verified natively.

## Stress conditions

Test source replaced during decode, file removed then restored, network-mounted local path unavailable, font deleted, settings changed during seek, refresh during GPU loss, repeated shell restart, and multiple editors targeting the same assignment. Use revision checks so a stale settings window cannot silently overwrite a newer CLI change.

## WPH-003 implementation status

Portable runtime support lives in `ascii-runtime::refresh` and `ascii-runtime::invalidation`; contract tests are in `crates/ascii-runtime/tests/refresh_scopes.rs`.

- `RefreshScope` names the five operations (`redraw`, `reload-source`, `restart-scene`, `reattach-desktop`, `rescan-library`). There is no catch-all scope and no Explorer-refresh alias. `RefreshController::dispatch` calls only the scope's `RefreshSubsystems` operations: redraw presents current state; reload stages and validates before swapping and keeps the last valid source on failure; restart applies `RestartPolicy` (seed, time, history); reattach rebuilds the host with current settings; rescan calls a local-only library operation that has no network capability.
- `LiveInvalidator` executes plans for the seven classes above. The settings registry (`ascii-config`) still owns which setting has which cost; runtime does not map keys. Glyph-atlas and source-decoder changes imply conversion. Uniform-only and scene-state changes apply immediately. Costly classes are debounced behind a trailing deadline capped by `max_wait`. A change is validated before anything mutates: an empty change or a settings revision that is not newer is rejected.
- Every job carries the assignment generation, settings fingerprint and the epochs of the classes it depends on. A completion is accepted only when none moved. A conversion that does not bake color is unaffected by a color change and carries no uniform state, so it cannot overwrite the newer color; a charset or font change discards it. Superseded cooperative jobs are cancelled through their token. Superseded non-cancelable decoders are isolated in a bounded quarantine and their output is always discarded.
- Host health is separate from refresh. Shell restart and surface loss reattach the host; GPU loss recreates the device; neither reloads the source or changes the assignment or settings. Failures per incident and incidents per window are bounded, and the result is an explicit `RecoveryState::Exhausted` that only a user `reattach-desktop` retries, with one attempt per request. Redraw during recovery returns `HostUnavailable` rather than reattaching. Requests carrying a stale settings revision return `RevisionConflict` with no side effects; refresh never writes settings. Persistent edits still go through `ascii-config` `SettingsController::apply_batch(expected_revision, ..)`, so a stale editor cannot overwrite a newer CLI change, and drafts and slider previews are never persisted by refresh.
- `asciiwall refresh --scope <scope>` parses the scopes. It returns an explicit unavailable-controller error because no controller control channel exists yet.

Contract-run tuple: Windows 11 Home x64 10.0.26300.10248, `rustc 1.100.0 (0ef1bc386 2026-11-09)`, `cargo test -p ascii-runtime --test refresh_scopes` (18 passed). The tests use no media or font fixtures. Source SHA-256 at the run:

- `refresh.rs`: `dcc4cd6ae8688621ce3477c23295b3ef39c4d8010944512371b0e5dc7b431e45`
- `invalidation.rs`: `f662f04b810eb8e42da81748b47dfae4d904f39cc7afa700402b8fba54844071`
- `tests/refresh_scopes.rs`: `08660bdc68a8ce2d5d39574fed644ce7d3f11b2795046995df6cedae4c145aff`

These record a portable unit run only. They are not native GPU or shell evidence.

Known limitations: the desktop host (`asciiwall-desktop`) is not yet wired to `RefreshController`, and no native GPU-loss or Explorer-restart evidence was recorded for this change. The tests use instrumented fakes, not a named OS/GPU/driver tuple. macOS and Linux hosts are deferred by user decision.

## WPH-004 implementation status

Portable runtime support lives in `ascii-runtime::source_watch`; contract tests are in `crates/ascii-runtime/tests/source_watch.rs`. No native file-notification adapter is wired yet: a host forwards OS notifications to `SourceWatcher::notify` and drives `poll`/`complete` itself.

- Scope grows only through explicit, bounded calls: `select_file` (user-selected file plus the references the user approved), `add_library_root` and `track_library_file` (a file that must resolve inside its root). Paths must be absolute and normalized. `notify` is a lexical match with no I/O, safe in a native callback; events outside the scope are ignored, and events for untracked files under a library root only raise one coalesced per-root rescan flag (`take_library_changes`).
- A reload is debounced (trailing quiet period capped by `max_wait`), then the selected path is canonicalized again and must still resolve to the selected file. The file stamp (size, modification time) must match the stamp from one quiet period earlier and must not change across the read; the path is re-canonicalized after the read. Bytes are bounded by `max_source_bytes`, must be non-empty and are hashed with SHA-256. Bytes equal to the active hash are not revalidated; bytes equal to a rejected hash repeat the earlier outcome without new work.
- The caller validates/decodes a `ReloadJob` on any thread and returns it through `complete`. A candidate is adopted only if its `ReloadContext` (assignment generation, settings fingerprint, apply revision) is current, no newer event arrived for the source, the validator accepted it, and every reference is approved or inside the same managed root. Otherwise nothing is swapped and the last valid source is kept with an explicit `RetainReason` (missing, inaccessible, unavailable, not a file, too large, truncated, incomplete, invalid) or an explained `DeniedChange` (path swapped, new reference, packaged reference, too many references). `rebind` accepts only a newer context and drops pending events, so an old file event cannot replace a newer assignment.
- Missing, inaccessible or offline paths are retried with bounded exponential backoff (`max_retries`, `max_retry_interval`); any later event retries again, so a recreated file or restored network mount is adopted once its bytes are complete and valid. Denials are not retried.
- Imported package directories registered with `protect_package` are immutable: their files cannot be selected or tracked, their events are ignored, and a watched recipe cannot newly reference a packaged path; the explanation asks for a package rebuild with a new content hash.
- An event storm coalesces into one pending entry per source. At most two jobs per source (the current one and one superseded one) are outstanding, and only the job that read the newest event's bytes can be adopted.

Contract-run tuple: Windows 11 Home x64 10.0.26300.10248, `rustc 1.100.0 (0ef1bc386 2026-11-09)`, `cargo test -p ascii-runtime --test source_watch` (16 passed). Fourteen scenarios use an instrumented in-memory filesystem (replace during decode, partial and racing writes, truncate/restore, remove/recreate, offline mount, 100 duplicate events, an event storm during decode, delayed stale validation, references outside the root, symlink swap, immutable packages, oversized files). One scenario runs replace-by-rename, truncate, remove/recreate and a real symlink swap through `LocalSourceFs` in a temporary directory. The tests use no media or font fixtures; scene bytes are synthetic strings. Source SHA-256 at the run:

- `source_watch.rs`: `9add7301c7c16226ad250da390ad614a580f52d442a7b0ca38cbef0ca7dcdbd2`
- `tests/source_watch.rs`: `f94adfb57fa9085e83ec1e5ba72a63344884c4a653e274728efd5b83d18b7407`

These record a portable unit run only, not native file-notification evidence.

Known limitations: no native watcher (`ReadDirectoryChangesW` or equivalent) is wired, and the desktop host does not yet drive `SourceWatcher`. Portable `std::fs` cannot open a file relative to a verified handle, so a path swap between the post-check canonicalization and the read is detected afterwards rather than prevented; a native adapter should open without following reparse points. Reference approval compares absolute paths lexically, so validators must report references in the same normalized form used at selection. macOS and Linux hosts are deferred by user decision.
