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
