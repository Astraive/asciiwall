# Library, import, and export user flows

> **Architecture update (2026-12-15):** these flows are hosted by the Library page of the Tauri 2 settings app; downloads, verification and import run in its Rust backend. See [app design: library download flow](app-design.md#library-download-flow-and-security) and [ADR 0005](../decisions/0005-daemon-and-tauri-settings-app.md).

## Local library first

The default library is installed packages and personal imports. Filters include source kind, tags, license, compatibility, motion level, low-power suitability, and installed version. Favorite and usage metadata stay local. No popularity ranking or telemetry service is required.

Online browsing is a separately enabled static-catalog view. It displays the last refresh time, signature/trust state, and expiration. A cached catalog can be browsed offline, but not presented as definitely current.

## Package details

Show name, authors, claimed license, attribution, package ID/version/hash, source mode, engine features, optional capabilities, file size, installation status, and customizable versus baked properties. An unsigned package is 'unverified origin'; a bad hash is an integrity error. Do not collapse those states.

A package requiring unavailable features can be imported for storage or opened as a static preview where safe, but Apply explains why live operation is blocked. Optional pointer/window effects are shown as unavailable without rejecting the entire wallpaper.

## Drag and drop

Recognize `.asciiwall`, supported local images, and supported video sources. Never treat an executable renamed as an image as safe. Multiple files open a batch summary with per-item validation and cancel; one bad item does not hide the others' outcomes.

Dropping media creates a local source entry, not a redistribution-ready package. Dropping an archive imports immutable package content. External URLs are not accepted as live media sources in v1.

## Conflicts and deletion

Same hash deduplicates. Same ID/version with different bytes asks for explicit local-variant handling. Removing an installed package lists active assignments that depend on it. Stop or replace those assignments first, or retain the package until no references remain.

Deleting a library reference must not delete the user's original photograph/video. 'Delete managed copy' is a separately labelled destructive action. Cache cleanup never deletes imported source or export files.

## Implementation status (UIX-004)

`ascii_ui::library` implements the Library page as a portable model in `crates/ascii-ui/src/library/` (`browse.rs`, `import.rs`, `remove.rs`, `command.rs`). It emits `UiCommand::Library(LibraryCommand)` and consumes receipts from the validation and library services. It has no native widgets. It does not read files, detect types, hash bytes or reach the network itself. A structural test enforces this. Behavior exercised by `cargo test -p ascii-ui --test editor_model -- --nocapture` (module `library_import`, 14 tests, run on the Windows development host; macOS and Linux runs are deferred by user decision):

- **Offline by default.** `LibraryBrowser::enter` emits only `LoadLocalIndex`, never a catalog refresh. Filters cover text, source kind, tags, claimed license, compatibility (supported or blocked), maximum motion level, low-power suitability, exact installed version and favorites. Sort is by name or by local last-use day. There is no popularity order. Favorites are stored through a local `SetFavorite` command.
- **Catalog view.** `CatalogView` must be enabled separately. When disabled, it refuses both opening and refresh. Opening it emits nothing and shows the cached snapshot's last refresh, expiry and signature state. A cached catalog always carries the "may not be current" notice, and an expired one carries the expired notice. A catalog whose signature was rejected shows no listings. Refresh is explicit and single-flight, and a stale completion is ignored.
- **Details.** `LibraryItem::details` lists name, authors, claimed license, attribution, ID, version, SHA-256, origin, integrity, source mode, required features, optional capabilities, compatibility, size, install status, customizable and baked properties, motion and low-power suitability. `states()` reports unverified origin, integrity error (hash mismatch), required-feature block, unavailable optional effects and missing source as separate states. Only an integrity error, a missing source or a required-feature block blocks Apply. Unavailable optional effects never do.
- **Drop and batch import.** `ImportBatch` takes dropped files only as the host's opaque `PickedFile` tokens and keeps only basenames. A dropped link is rejected at once and its URL is not kept. Each file is sent to the validation service with `InspectFile`, at most two at a time. The type comes from the service receipt, not from the extension. An executable renamed `holiday.png` gets its own "executable content" rejection. An image or video is stored as a reference or as a managed copy, as the user chose. An archive is installed as immutable package content. Each item keeps its own receipt, so one bad item never hides another. If the service refuses to store a package whose required features are unavailable, only that item is rejected. If the service allows storage, the package is installed with its Apply-blocking reason and whether a static preview is available. Unavailable optional effects are listed but never reject the package.
- **Cancel.** Queued items and in-flight inspections become Cancelled, and late receipts for them are ignored. A store that was already sent commits atomically and reports its real receipt. Completed imports are kept. No new work starts after cancel.
- **No implicit activation.** `LibraryCommand` has no activation variant. `open_in_editor` emits `OpenInEditor`, which opens a draft. Apply stays the editor's separate `ApplyAssignment`. Tests check that every command a library flow emits is not an Apply.
- **Dedupe and conflicts.** A `Deduplicated` receipt (same hash) reports "already in library" and stores nothing. An `IdentityConflict` receipt (same ID and version, different bytes) opens a prompt that shows both hashes from the receipt. The choices are keep installed (nothing is stored) or keep as a local variant (`CreateLocalVariant`). There is no overwrite choice.
- **Removal.** `RemovalFlow` lists active assignments, local variants and in-use reports before removal and refuses while any remain. It offers Stop (`StopAssignment`), Replace (`ChooseReplacement`) and Retain. A dependency that appears later (a `Refused` receipt) shows the list again. Removal names one exact `(id, version, sha256)`, so previous immutable versions stay installed.
- **Originals and managed copies.** "Remove from library" never deletes bytes. A referenced personal source does not offer "Delete managed copy". No command carries a file path, so nothing can delete the user's original. "Delete managed copy" is the only destructive option. It needs its own confirmation, which works once; declining or reusing it deletes nothing. `cache_cleanup` removes only `DerivedCache` and lists user originals, imported source copies, managed packages (including previous versions), local variants and exports as preserved.

Not implemented or not verified: native Library panels and drag-and-drop hosting, controller mapping of these commands to `ascii-package` inspection and the `ascii-library` index (for example `RemoveEntry` to `Library::remove_entry`), screen-reader announcements, and the manual procedure below.

### Keyboard-only import and removal walkthrough (UIX-004, not yet executed)

Run this on a Windows desktop once a native Library panel hosts these models. Record the date, build revision and results here. No result has been recorded.

1. Disable the network. Open the Library with the keyboard only and confirm no network request is made.
2. Drop a provenance-labelled image, video and `.asciiwall` package, an executable renamed with an image extension, and an archive that conflicts with an installed ID and version. Inspect each receipt and the conflict prompt.
3. Open the details of an unsigned package, a package with a corrupt byte, a package that needs an unavailable required feature and one with an unavailable optional effect. Confirm each state is reported separately.
4. Remove the reference to the imported image, then delete a managed copy through its separate confirmation. Compare hashes of the original files before and after.

## Export and sharing

Use a review wizard: choose portable source or baked mode; resolve all assets; inspect rights/attribution; choose included originals; review private metadata; validate; save locally. No upload happens after Save. Sharing to the community is a separate contribution workflow.

Batch export uses bounded concurrency, per-item output naming, overwrite protection, and a result summary. A failed item does not produce a success-named partial archive. Cancel preserves completed valid outputs and deletes incomplete temporary files.

### Implementation status (UIX-007)

The export wizard and batch runner are portable models in `crates/ascii-ui/src/export.rs`. There are no native widgets yet. The behavior below is exercised by `cargo test -p ascii-ui --test editor_model export_wizard -- --nocapture`:

- **Review order.** `ExportWizard` steps through Mode, Assets, Rights, Originals, Privacy, Validate, Destination, Review and Done. `Next` is refused while a lossy mode change is pending, a required asset is unresolved, the current plan is not validated, or an existing destination lacks overwrite consent.
- **Local only.** The wizard can emit only four commands: `validate-plan`, `save-local`, `revalidate-output` and `cancel-save`. None of them uploads, shares, publishes or addresses the live assignment. After the save commits, the wizard emits `RevalidateOutput` with the receipt's SHA-256 and length. The controller rehashes the saved file, because `ascii-ui` has no hashing dependency (UIX-005 audit), and reports the result with `Revalidated`.
- **Rights and originals.** Originals start excluded and must be selected one at a time. An original whose rights forbid redistribution cannot be selected. A local import is always summarized as "local import; redistribution not cleared". Selecting an original adds its size to the estimate and raises an `OriginalIncluded` warning that shows its rights.
- **Privacy.** Metadata in the diagnostics, path-history, machine-identifier, app-rule and permission categories is never written to a plan. The review lists the excluded keys as a warning.
- **Warnings before Save.** Mode loss, uncleared rights, included originals, font substitutions and excluded private fields are `ExportWarning`s. Save is refused until every current warning is acknowledged. Confirming a lossy mode change counts as acknowledging its losses.
- **Overwrite consent.** An existing destination needs `ApproveOverwrite`. Without it, Save is refused and the old bytes stay. The test checks this against a real file.
- **Batch.** `run_batch` runs each item through the VID-014 transaction (`ascii_render::commit::export` with `LocalCommitter`). Concurrency is bounded by `MAX_BATCH_CONCURRENCY` (4). `batch_destinations` builds per-item names: sanitized stems, mode extensions, case-insensitive `-2` suffixes, and a suffix on Windows device names. Items are refused before any work when a destination is duplicated, exists without per-item consent, has a blocking plan issue, or uses a producer whose kind differs from the plan.
- **Failure and cancel.** An output whose grid differs from its plan fails before commit. The mixed-batch test covers one item saved, one encoder failure, one refusal (existing file, no consent), one cancel while running, and one item that never started. Only the completed output exists, it matches its receipt digest, the existing file is unchanged, and no `.asciiwall-export-` staging file remains. `BatchReceipt::summary` counts each outcome.

Not implemented or not verified: the export wizard in the Tauri settings app and its keyboard capture (the manual procedure in the UIX-007 test plan is NOT RUN); wiring the PKG-010 packer and the video encoder in as `ExportProducer`s in the desktop app (the tests use the real text producer and scripted producers for portable packages); and evidence on macOS or Linux, which is deferred by user decision.
