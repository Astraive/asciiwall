# Editor, preview, and customization UX

## Preview fidelity

The preview uses the same conversion algorithms, glyph tables, settings resolver, and scene time model as desktop rendering. It may use a lower temporary grid/FPS for responsiveness, but must show that approximation and offer a full-quality still frame.

A preview canvas simulates local cursor/click/window obstacles without enabling global observation. Provide an example draggable rectangle to demonstrate window avoidance. Clearly label this as simulation, not evidence that the current OS adapter can supply window geometry.

## Control grouping

Basic: source, preset, colors, character density, speed, Apply. Advanced: sampling, calibrated glyph density, structural weights, dithering, temporal stability, alpha, font metrics, reaction force/radius, transition policy, and per-node graph properties.

Each slider has a typed numeric entry, unit, bounds, reset button, default marker, and effective-value explanation. A control disabled by a capability still exposes help text. Expensive controls debounce changes and show a generation-aware preview state.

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

Not implemented or not verified: native panels, focus order and screen-reader output; the desktop application does not yet host this model, so no command reaches a real wallpaper host from the editor. Apply-all is applied target by target by the controller; there is no cross-output atomic commit. `ApplyFailure::Transition` is not yet produced by a real controller mapping.

### Native walkthrough (D12, not yet executed)

Named manual script for the ignored test `draft_apply::d12_native_walkthrough_manual`. Run it on a Windows desktop once a native editor panel hosts `EditorModel`, and record the date, build revision, display setup and results here. No result has been recorded.

1. With two displays, open the editor with the keyboard only. Import a source, preview (Ctrl+P), apply (Ctrl+Enter) to the selected display, stop (Ctrl+Shift+Period) and export (Ctrl+E). Confirm only the selected display changed.
2. Start an Apply of a large source and press Escape before it finishes. Confirm the old wallpaper stays visible and the CLI reports the old saved revision.
3. Start an Apply, switch to the other display and choose Retain. Confirm neither display changes and the draft reappears on the first display.
4. With unapplied edits open, change the assignment from the CLI. Confirm the conflict prompt shows the CLI revision and nothing is overwritten.
5. Choose Apply to all with Span, then with independent fit. Confirm the prompt text and the resulting fit on each display.
6. Use a content that needs pointer observation with observation denied. Confirm the explanation stays visible and preview/apply still work.

## Source repair

A moved local file shows its previous basename and a Locate action. Do not recursively scan the user's drive or upload hashes to find it. A font missing on another machine falls back only with clear notice; portable export should include an approved font or resolve to a built-in choice.

## Export preview

Show the exact exported resolution/grid, frame rate, duration, color mode, source kind, included assets, and license summary. Text export may lose foreground/background richness; baked video loses editable character structure. Warn before changing modes and keep source originals untouched.
