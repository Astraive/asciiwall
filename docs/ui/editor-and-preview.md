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

## Source repair

A moved local file shows its previous basename and a Locate action. Do not recursively scan the user's drive or upload hashes to find it. A font missing on another machine falls back only with clear notice; portable export should include an approved font or resolve to a built-in choice.

## Export preview

Show the exact exported resolution/grid, frame rate, duration, color mode, source kind, included assets, and license summary. Text export may lose foreground/background richness; baked video loses editable character structure. Warn before changing modes and keep source originals untouched.
