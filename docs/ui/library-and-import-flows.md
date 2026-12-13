# Library, import, and export user flows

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

Not implemented or not verified: native egui wizard and keyboard capture (the manual procedure in the UIX-007 test plan is NOT RUN); wiring the PKG-010 packer and the video encoder in as `ExportProducer`s in the desktop app (the tests use the real text producer and scripted producers for portable packages); and evidence on macOS or Linux, which is deferred by user decision.
