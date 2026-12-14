# Editor, preview, and customization UX

> **Architecture update (2026-12-15):** the editor and preview are hosted by the Tauri 2 settings app (Scenes and Customize pages) instead of the Win32 controls window; previews are engine `CellGrid` frames drawn on a canvas. See [ADR 0005](../decisions/0005-daemon-and-tauri-settings-app.md) and [app design](app-design.md).

## Preview fidelity

The preview uses the same conversion algorithms, glyph tables, settings resolver, and scene time model as desktop rendering. It may use a lower temporary grid/FPS for responsiveness, but must show that approximation and offer a full-quality still frame.

A preview canvas simulates local cursor/click/window obstacles without enabling global observation. Provide an example draggable rectangle to demonstrate window avoidance. Clearly label this as simulation, not evidence that the current OS adapter can supply window geometry.

## Control grouping

Basic: source, preset, colors, character density, speed, Apply. Advanced: sampling, calibrated glyph density, structural weights, dithering, temporal stability, alpha, font metrics, reaction force/radius, transition policy, and per-node graph properties.

Each slider has a typed numeric entry, unit, bounds, reset button, default marker, and effective-value explanation. A control disabled by a capability still exposes help text. Expensive controls debounce changes and show a generation-aware preview state.

Scene-defined controls (UIX-008) appear in their own group and behave like ordinary controls. They can only target allowlisted core visual settings and built-in node parameters. See "Implementation status (UIX-008)" in `docs/settings/settings-precedence-and-presets.md`.

## Comparison tools

Offer original raster versus ASCII, density versus structural matching, before/after settings, and a paused frame inspector. Inspect a cell's chosen glyph, luminance, foreground/background, and matching score in developer mode without logging source pixels.

Keep color-space/crop/grid choices visible; comparing two different crop or scaling setups is not an honest algorithm comparison. Use fixed seeds and identical time when comparing procedural variants.

## Implementation status (UIX-003)

The portable editor model lives in `crates/ascii-ui` (no native widgets yet). What exists and is exercised by `cargo test -p ascii-ui --test editor_model`:

- **Shared-engine preview** (`preview.rs`). `ConversionPlan::from_effective` reads the resolver's effective values (`conversion.matcher`, `grid.columns`, `grid.fit`, `conversion.sample`, `conversion.dither`, `color.foreground`/`color.background`, `scene.seed`, `playback.fps`). `render_preview` plans quality with `ascii_render::RenderPlan::preview` and converts with the production `convert_density_detailed` or `convert_structural` against the caller's measured glyph table. Tests compare preview cells with direct engine calls at the saved grid and at a reduced grid, and check that the scene step index, presentation time and seed are carried into each frame.
- **Labelled approximation.** A responsive preview reduces the grid to `PreviewPolicy::max_cells` and caps pacing at `ui.preview-fps`. `PreviewFrame::approximation_label` names the reduced grid and frame rate (for example "20 fps instead of 30 fps") and points to `PreviewFidelity::FullQualityStill`, which renders the saved grid exactly.
- **Generation-aware scheduling.** `PreviewScheduler` debounces edits by `ui.preview-debounce-ms`. Each edit cancels the token of every in-flight job. Delivery accepts only the newest, uncancelled generation, so a late result (failed, cancelled or even successful) cannot reach the canvas. States are `Pending`, `Rendering`, `Ready` and `Error`. An error keeps the last good canvas. Jobs are tracked through weak references, so a dropped or abandoned job frees its slot. The scheduler holds no reference to the applied assignment or the saved draft. Its policy reads only `ui.preview-*` keys, so it does not depend on the desktop's `playback.fps` budget.
- **Simulated interaction** (`simulation.rs`). Cursor, clicks and a draggable example window are preview-local Q0.16 values that feed the shared scene engine as `ApprovedSnapshots`. A test shows they change a `ParticleFieldGenerator` frame. The crate has no `ascii-platform` dependency, which the contract test and `tests/contracts/engine_boundaries.rs` both enforce, so it cannot request consent, hooks or window geometry. Simulated input must carry `SIMULATION_NOTICE`.
- **Control catalog** (`settings.rs`). The basic panel contains source, preset, `color.mode`/foreground/background, `grid.columns`, `playback.speed` and Apply. Advanced groups cover sampling, calibrated density (charset), matcher weights, dithering, temporal stability, alpha, font metrics, reaction strength/radius, transitions and scene node properties. Bounds, defaults and types come from the `ascii-config` descriptors. Every slider has typed numeric entry with bounds checking, a unit, a reset value, a default marker and an effective-value explanation that gives the source layer or the constraint reason and rule. Controls disabled by a missing capability keep their help and name the capability. Conversion-only controls explain why they do not apply to baked video or procedural sources.
- **Comparisons and inspector** (`compare.rs`). Original/ASCII uses the frame's exact fit transform. Density/structural renders both matchers from one request and refuses dithered plans. Before/after is refused when source, crop, filter, grid, color space, seed or time differ, and the refusal names the fields. `inspect_cell` reports the glyph, the mean linear luminance of the retained patch, the foreground and background colors, and the density coverage error. It reports no score for structural output, because the engine does not expose a per-cell structural score, and none for dithered output. `PreviewFrame`'s `Debug` output omits cells and patches.

Not implemented or not verified: native egui panels and keyboard/screen-reader behavior, the manual "observation denied" procedure, log inspection on a running app, `conversion.sample=bilinear` (preview reports it as unsupported because the engine has no bilinear cell filter), palette color modes and the mapping of tone/shape weights, candidate count and temporal stability into the preview conversion. The preview currently converts with fixed foreground/background colors and no temporal history.

## Editing transactions

Draft changes are separate from the active wallpaper. Apply validates, prepares resources, transitions, then commits. Undo/redo manipulates the draft. Revert loads the saved revision. Simultaneous CLI edits create a conflict resolution prompt instead of silent overwrite.

Offer 'Apply to selected output' by default. 'Apply to all' requires an explicit choice and explains independent fitting versus spanning. Customizations should be saved as local variants, not destructive edits to signed package bytes.

### Implementation status (UIX-002)

`ascii_ui::editor::EditorModel` (`crates/ascii-ui/src/editor/model.rs`) implements the D12 contract `dispatch(EditorAction) -> Vec<UiCommand>` as a portable model. It has no native widgets. Behavior exercised by `cargo test -p ascii-ui --test editor_model -- --nocapture` (module `draft_apply`, which drives the real WPH-002 `ascii_runtime::ApplyTransaction` per output through a test bridge and prints a command/revision trace):

- **Per-output draft.** The draft belongs to exactly one output and records the saved revision it started from. It is separate from the saved assignment and the visible wallpaper. Undo/redo walk a bounded history (`MAX_UNDO_DEPTH`, 64) of content and settings changes. Revert reloads the saved revision. Cancel drops the draft and retires any in-flight preview or Apply ticket (`CancelApply`). None of these emits an Apply. Tests check that saved and visible wallpaper stay at the old revision after Cancel during a held preparation.
- **Transactional Apply.** `UiCommand::ApplyAssignment` carries an editor ticket, explicit targets and each target's expected revision. The draft is rebased only when the controller reports `Committed` for the current ticket. A failure or discard keeps the draft for a retry and leaves the saved assignment alone. Tests inject decoder, GPU-preparation and native-switch failures; saved and visible wallpaper stay at revision 1 until a retry commits.
- **Stale work.** Switching output, Cancel, Revert or a newer request retires the preview/Apply tickets. Closing the panel retires the preview. A late `PreviewReady` or `ApplyFinished` for a retired ticket is recorded as `StaleCompletionIgnored` and never touches the newly selected output's draft. Tests switch output while the preparation is held, then release the old generation.
- **Two writers.** A newer saved revision from another writer (CLI) raises `EditorPrompt::Conflict` with the current revision when the draft has unapplied changes. That happens on notification, on a controller `Conflict` reply, or when a discarded Apply leaves the draft behind. Apply is refused until the user chooses `Reload` or `KeepEditsOnCurrent`. `KeepEditsOnCurrent` re-bases the edits explicitly and applies nothing. A clean draft follows the other writer silently. Tests cover the race (the CLI commits before the UI hears about it) and the CLI committing during a held UI preparation; the controller discards the old generation.
- **Scope.** Apply targets the selected output only. `RequestApplyAll(IndependentFit | Span)` opens a confirmation that names the fit. The confirmed request lists every connected output with its own expected revision. Nothing infers apply-all from an output switch or equal display sizes. The next Apply is single-output again.
- **Switch prompt and panel.** Switching away from unapplied edits prompts Save (apply to the draft's own output, then switch), Discard, Retain (keep the draft associated with its original output) or Stay. The prompt warns when an Apply in flight will be cancelled. A retained draft whose base fell behind raises the conflict prompt when its output is selected again. Closing and reopening the panel keeps the draft with its original output and explains it (`unapplied_explanation`). Previews are not preserved.
- **Resets.** Reset control, reset section and reset assignment stage override removals with the CFG-003 semantics (`reset_control`, `reset_section`, `reset_assignment`). They reveal the next lower layer, are undoable and emit nothing. Permission grants, autostart, network and destructive actions stay `SideEffect`s outside this history; editing them is refused with `EditError::SeparateAction`.
- **Variants.** `SaveVariant` emits only portable (P) values with the base content reference. It never changes package bytes.
- **Keyboard.** `EditorAction::for_shortcut` maps Ctrl+Z, Ctrl+Y/Ctrl+Shift+Z, Ctrl+P, Ctrl+Enter, Ctrl+Shift+R, Escape, Ctrl+Shift+Period and Ctrl+E. The contract test drives import, preview, apply, stop and export through it, and the missing-capability explanation stays visible throughout.

- **Panel view model.** `ascii_ui::editor::EditorPanel` (`crates/ascii-ui/src/editor/panel.rs`) is what a native panel draws for the model: output tabs (positional label, selected, unapplied, kept-draft and saved revision, stated in text), the D12 action bar with each action's local shortcut, the open prompt with its concrete choices (Apply then switch / Discard / Keep as draft / Stay; Keep my edits / Reload; Apply to all / Cancel), the unapplied-draft and missing-capability lines, in-flight work and notices. Each action's enabled state comes from dry-running `dispatch` on a copy, so the panel never offers an action the model refuses, and a disabled action shows the model's own reason (for example "Answer the open question first." while the switch prompt is open). Apply is labelled with its exact target ("Apply to Display 1 only"). `accessibility_model` exposes tabs, actions, a status node and the prompt as a modal dialog; its validation is empty in every tested state. `draft_controls` builds the editor controls from the draft's layers with the model's constraints. Tests: `cargo test -p ascii-ui --test editor_model panel -- --nocapture` (three tests in `draft_apply::panel`, against the same WPH-002 controller rig).

Desktop host: `apps/asciiwall/src/desktop_ui/editor.rs` hosts this model in `asciiwall-desktop` (Editor button in the controls window). Apply there is a real scene switch on the running wallpaper host, answered per target. See "Desktop pages" in `docs/ui/information-architecture.md`. Tests: `cargo test -p asciiwall-windows --bin asciiwall-desktop desktop_ui::editor` and `desktop_ui::native_tests::editor_window_applies_through_the_desktop_scene_switch`.

Not implemented or not verified: screen-reader output and the D12 native walkthrough below (not yet run on a named host). The desktop shows one scene on every display, so a selected-output Apply with several displays is refused rather than applied to one display only. Apply-all is applied target by target by the controller; there is no cross-output atomic commit. `ApplyFailure::Transition` is not yet produced by a real controller mapping.

### Native walkthrough (D12, not yet executed)

Named manual script for the ignored test `draft_apply::d12_native_walkthrough_manual`. Run it on a Windows desktop with the `asciiwall-desktop` Editor window (which now hosts `EditorModel`), and record the date, build revision, display setup and results here. No result has been recorded.

1. With two displays, open the editor with the keyboard only. Import a source, preview (Ctrl+P), apply (Ctrl+Enter) to the selected display, stop (Ctrl+Shift+Period) and export (Ctrl+E). Confirm only the selected display changed.
2. Start an Apply of a large source and press Escape before it finishes. Confirm the old wallpaper stays visible and the CLI reports the old saved revision.
3. Start an Apply, switch to the other display and choose Retain. Confirm neither display changes and the draft reappears on the first display.
4. With unapplied edits open, change the assignment from the CLI. Confirm the conflict prompt shows the CLI revision and nothing is overwritten.
5. Choose Apply to all with Span, then with independent fit. Confirm the prompt text and the resulting fit on each display.
6. Use a content that needs pointer observation with observation denied. Confirm the explanation stays visible and preview/apply still work.

## Source repair

A moved local file shows its previous basename and a Locate action. Do not recursively scan the user's drive or upload hashes to find it. A font missing on another machine falls back only with clear notice; portable export should include an approved font or resolve to a built-in choice.

### Implementation status (UIX-005)

`ascii_ui::library` (`crates/ascii-ui/src/library.rs`) implements source and font repair as a portable model. It emits `UiCommand::Repair(RepairCommand)` and has no native widgets. Behavior exercised by `cargo test -p ascii-ui --test editor_model -- --nocapture` (module `source_repair`, 11 tests, run on the Windows development host; macOS and Linux runs are deferred by user decision):

- **Basename only.** `MissingSource` reduces the previous location to its last component as soon as it is built. The full path is not stored. Control and bidi-override characters are removed and the name is limited to 96 characters. Announcements, errors and `Debug` output contain only basenames. A rejection detail from the import service is cut at its first path-like word and replaced with that path's basename.
- **Locate.** `SourceRepair::locate` emits only `PickReplacement`, which asks the host for its native single-file picker. If the picker is cancelled, nothing is emitted and the reference, its revision and the visible wallpaper stay unchanged. A chosen file reaches the controller only as an opaque `PickedFile` token in one `InspectReplacement`, which goes to the validated import service. The model never holds the chosen file's path.
- **Failures.** `RepairError` separates a missing file, an invalid replacement (unsupported format, service rejection, or a different media kind than the missing source), permission denial and font incompatibility. Each has a short message and one action. A failure emits nothing. The flow never re-inspects or re-imports a file by itself; only a new Locate does. Repeated, cancelled or superseded completions are ignored.
- **Last valid wallpaper.** `visible()` stays the last valid wallpaper (or the consented fallback the caller passes in) while the replacement is being validated and saved. A save failure keeps it. Only `repair_saved` for the current ticket changes it.
- **Where the repair is saved.** A local reference gets `UpdateLocalReference`, which carries the import receipt and the expected revision. A source inside a signed or immutable package gets `CreateRepairVariant`, which names the package version. Package bytes and the user's original files are never edited.
- **Fonts.** `resolve_font` reuses `ascii_config::validate_font_face`, so there is no system-path fallback. It reports why a font cannot be used: the package declares no font, the declared font is missing on this machine, the declared font is incompatible, the face is not an approved built-in, or the identifier is malformed (for example a path). The fallback must itself be an approved built-in. A substitution is always shown as a notice. `use_builtin_fallback` stores the explicit choice as a local `SetFontOverride`.
- **Font export.** A redistributable package font is exported with its license and notice (`ExportFont::PackageAsset`). An approved built-in face is exported as is. Any substitute needs a single-use `SubstitutePrompt` approval. This covers a missing or incompatible font and a package font whose license forbids redistribution. The resulting `ExportFont::ApprovedSubstitute` carries the reason and the original package font's notice. Declined or reused approvals are refused.
- **No discovery.** A structural test checks that `library.rs` uses no filesystem, process, environment, hashing or network APIs, and that `ascii-ui` has no media, library, platform or HTTP dependency. Repair cannot scan directories, hash files or look anything up online.

Not implemented or not verified: native Library/Editor panels, the host file picker and its permission handling, the controller mapping of these commands to the import service and library index, screen-reader announcements, and the manual procedure below.

### Moved-file and missing-font walkthrough (UIX-005, not yet executed)

Run this on a Windows desktop once a native panel hosts `SourceRepair` and `FontRepair`. Record the date, build revision and results here. No result has been recorded.

1. Assign an imported image, then move the file. Reopen the editor and confirm the notice shows only the file name, and the old wallpaper stays visible.
2. Choose Locate, then cancel. Confirm nothing changed and no further prompt appears.
3. Choose Locate and pick a file you cannot read, then a different media type, then a supported image. Confirm each error is distinct, the old wallpaper stays until the valid file is saved, and no other files are opened. Use a file-activity monitor to check this.
4. Open a package that uses `package-font` from a fixture made on another machine without its font. Confirm the substitution notice. Then export, and confirm export asks for approval before it uses a built-in font.
5. With a screen reader on and network traffic monitored, repeat steps 1 to 3. Confirm announcements contain no folder names and no network requests are made.

## Export preview

Show the exact exported resolution/grid, frame rate, duration, color mode, source kind, included assets, and license summary. Text export may lose foreground/background richness; baked video loses editable character structure. Warn before changing modes and keep source originals untouched.

Status (UIX-007): `ExportJobPlan::preview_fields` builds the preview rows. `ExportWizard::preview` returns them only when the service's validated snapshot equals the current plan, so any later edit hides the preview and a late answer for the old plan is refused as stale. Choosing a lossy mode only raises a pending change that names its `RepresentationLoss`es. The mode changes on confirmation. Export grid and frame-rate edits change the wizard's copy of the live output settings, never the live assignment. An unknown duration is shown as "unknown". Export progress is phase-based (`export_task`, with the phases Preparing, Producing, Validating and Publishing), like every UIX-001 long task. A batch measures only the items it enumerated itself (`batch_task`). A missing video encoder is reported as a blocking plan issue before Save. For details and what is not yet verified, see [export implementation status](library-and-import-flows.md#implementation-status-uix-007).
