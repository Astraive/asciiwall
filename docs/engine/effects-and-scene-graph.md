# Effects and declarative scene graph

## Stable v1 graph

The draft v1 portable graph has character-frame outputs, a fixed built-in node registry, and explicit input slots. Raster source nodes include conversion internally; generators have no inputs, unary effects use slot 0, and the binary composite uses slots 0 and 1. The [scene schema](../package/scene-schema.md) is the authoritative portable contract. The loader validates IDs, arity, bounds, acyclicity, and output reachability.

### Compiler and executor (implemented, FX-001)

`compile_scene(scene, &Budget) -> Result<SceneProgram, Error>` in `crates/ascii-scene/src/graph.rs` consumes the `ascii-package` scene document; it does not keep a second permissive model. It rejects missing output, duplicate ids, missing endpoints, cycles, duplicate destination slots, unreachable nodes and arity violations with a deterministic JSON location (`compile_scene_diagnosed`), and checks the 1..128 node and 0..256 edge bounds before it estimates resources. The program carries a stable topological order, and its cache key covers that order, parameters, source generation, grid, font fingerprint and timeline epoch, so reordering noncommutative effects changes both output and identity. `SceneProgram::fit` estimates cells, work, history, reaction state and source costs for a grid, rejects impossible dimensions and suggests a cheaper grid percentage when the quality does not fit.

`SceneExecutor` runs one compiled program. Compilation is pure, so an invalid candidate never produces a program to swap in; a candidate that compiles but fails the host budget fails before allocating, and dropping it releases everything it held. The active executor keeps its history and output unchanged throughout.

- **Evidence:** `cargo test -p ascii-scene --test scene_graph` covers topology rejection locations, 128/256 bounds versus 129/257, determinism and order-sensitive cache identity, raster sources through the provider, budget rejection before allocation, history release on scope change, the closed v1 model, and `invalid_candidate_graphs_leave_the_active_program_unmodified` (an active trails executor matches a never-disturbed control frame for frame across a cyclic candidate and an over-budget candidate).
- **Limitations:** CPU reference only; no GPU executor parity. macOS/Linux evidence is deferred by user decision.

## Later typed-graph architecture

The internal engine may evolve toward typed ports for raster, character grid, scalar/vector fields, event impulses, palettes, and presentation layers. Those richer ports are not accepted by the v1 package schema. Publishing them requires a versioned schema/feature extension and explicit type checks. All v1 and proposed typed graphs remain DAGs; this proposal admits no feedback node or cycle exception. A separate future reviewed decision must define any bounded-feedback node and its contract before an exception is considered.

A package contains data selecting built-in node kinds and validated parameters. It does not contain Rust, Lua, JavaScript, shell commands, arbitrary mathematical expressions, or user shaders. This enables rich customization without making every wallpaper an executable extension.

## Effect stages

**Before conversion:** crop, resampling, exposure, tone adjustment, edge extraction, and palette preparation.

**Character space:** glyph substitution, density modulation, cell displacement, color waves, bounded glitch, ripple distortion, character trails, and particle overlays.

**Pixel space:** opacity, tint, vignette, scanline simulation, restrained bloom, crossfade, and approved compositing.

Do not claim equivalent results when the same visual label operates in different spaces. A pixel-space ripple on baked video is not a character-grid ripple.

### glyph-color contract (FX-002)

`glyph-color` is a unary character-space operator (slot 0 only) implemented in `crates/ascii-scene/src/effects/glyph_color.rs` and shared by wallpaper, preview and deterministic bake. It is a character tint, not a post-raster color filter.

- Config: `color` is required `#RRGGBBAA`; `strength` is a required finite number in `0..=1`. Anything else is rejected before any allocation.
- Blend rule: for each non-blank cell, foreground RGB moves toward the tint RGB by weight `w = strength * tint_alpha` in Q8 (`out = (in*(256-w) + tint*w + 128) >> 8`). Glyph identity, foreground alpha, backgrounds and blank cells are preserved; grid size and timing are unchanged.
- Identity: strength 0 or a fully transparent tint returns the input unchanged. The operator keeps no history and uses no offscreen target; its only logical allocation is the output frame (12 bytes per cell, 0 when identity).
- Presets: `neutral` (`#ffffffff`, 0), `soft-tint` (`#66ccffff`, 0.25), `full-tint` (`#66ccffff`, 1). Descriptors and tooltips are exposed as `GLYPH_COLOR_DESCRIPTOR` / `GLYPH_COLOR_PRESETS`; CFG owns persistence and UI binding.
- Reduced motion does not affect this operator (it is stateless and time-independent); saved seed/palette are never altered.
- No p95 timing or GPU-tolerance claims are made; the output is a pure CPU function and fixtures compare exact cell hashes.

### glitch contract (FX-008)

`glitch` is an engine effect/preset at the character-effect stage, not a draft-v1 graph node (`GLITCH_DESCRIPTOR.is_graph_node == false`). It is implemented in `crates/ascii-scene/src/effects/glitch.rs` and is a pure function of `(input frame, config, timeline time, reduced-motion flag, Budget)`, so wallpaper, preview and deterministic bake produce identical cells.

- Config (registry keys `effects.glitch.*` are consumed, not owned): `enabled` (default false), `strength` finite `0..=1` (default 0.1, stored as milli-units), `interval_ms` integer `100..=60000` (default 3000) and an independent `u32` seed. Invalid values are rejected before any allocation.
- Schedule: the timeline is cut into `interval_ms` slots; slot `k` holds one burst of `min(120, interval/2)` ms at a SplitMix64-derived jitter inside the slot. The schedule depends only on seed and time, never on frame rate, and there are no timers, callbacks or queues, so interval bounds cannot grow a queue.
- Burst content: `ceil(cells * strength * 0.25)` cells (at least 1, at most 2048) are either substituted from `#%&*+/<=>?@\|~` (non-blank cells only) or replaced by the input cell at most 4 columns away in the same row, never leaving the grid. Colors are never brightened, so there is no full-screen flash (a visual-comfort bound, not a medical flash-safety claim).
- Identity: disabled or zero strength, reduced motion, and times outside a burst return the input unchanged. The effect keeps no history and no offscreen target; the only logical allocation is the output frame (12 bytes per cell, 0 when identity), checked against `Budget::max_frame_bytes` before allocation.
- Reduced motion: the flag is read on every call, so enabling it mid-burst yields the unmodified immutable cells on the next frame; disabling resumes the same deterministic burst. Seed and palette are never altered.
- Presets (`GLITCH_PRESETS`): `off`, `safe-default` (registry defaults, off until enabled), `restrained` (enabled, 0.05 every 5000 ms), `reduced-motion` (no glitch). Tooltips ship in the descriptors.
- Evidence: fixtures on 4x4 and 240x68 grids (plus 1-column grids) with exact cell hashes over a 600-step run; no p95 timing or GPU-tolerance claims are made.

### cell-displacement contract (FX-017)

`cell-displacement` is a first-party bounded character-space operator at the `character-effect` stage (not a draft-v1 graph node, `CELL_DISPLACEMENT_DESCRIPTOR.is_graph_node == false`), implemented in `crates/ascii-scene/src/effects/cell_displacement.rs`. It is a pure function of `(input frame, config, timeline time, reduced-motion flag, Budget)`, so wallpaper, preview and deterministic bake produce identical cells. It moves whole cells and is not a pixel-space warp of a baked image.

- Config (registry keys are consumed, not owned): integer `max_offset_cells` in `0..=32` (default 0) and an independent `u32` seed. Anything else is rejected before any allocation. There is no external field socket or expression in v1; the field is an internal integer triangle-wave function of cell, time and seed (see the module docs), with `|dx|, |dy| <= max_offset_cells`.
- Gather rule: output cell `(x, y)` takes the input cell at `(x + dx, y + dy)` from an immutable input snapshot into a separate output buffer written once per cell, so there are no mid-pass mutations or torn writes. Glyph, colors and the grid/font contract are preserved.
- Clipping/fill policy: a source outside the grid yields the blank cell; nothing outside the grid is read. Offset 0 is the exact identity.
- Identity and resources: offset 0 or reduced motion returns the input unchanged. No history and no offscreen target; the only logical allocation is the output frame (12 bytes per cell, 0 when identity), checked against `Budget::max_frame_bytes` before allocation.
- Reduced motion selects identity; it is read each call and never alters the saved seed or palette.
- Presets (`CELL_DISPLACEMENT_PRESETS`): `identity` (0, reset value) and `gentle` (max 1 cell), with tooltips.
- Evidence: exact fixtures on 4x4, 240x68 and 1-column grids with cell hashes over 600 steps; no p95 timing or GPU-tolerance claims are made.

### particle-overlay contract (FX-019)

`particle-overlay` is an engine effect/preset at the `character-effect` stage, not a draft-v1 graph node (`PARTICLE_OVERLAY_DESCRIPTOR.is_graph_node == false`); v1 graph authors keep using existing nodes or baked output until an extension is approved. It is implemented in `crates/ascii-scene/src/effects/particle_overlay.rs` and is a pure function of `(input frame, bound config, font table, timeline time, global cap, reduced-motion flag, Budget)`, so wallpaper, preview and deterministic bake produce identical cells at any frame rate.

- Config (registry keys are consumed, not owned): `enabled` (default false), emission `0..=1000` per second, lifetime `0.05..=30` s, alpha `0..=1`, artist `cap <= 20000` and an independent `u32` seed. NaN/infinite/out-of-range values are rejected before any allocation.
- Effective cap: `min(artist cap, global cap, 20000, ceil(emission x lifetime) + 1)`. The global cap is the scene particle cap or the remaining global budget shared by all overlapping particle effects, so overlapping effects share one cap rather than separate unchecked caps.
- Pool model: emission is a fixed-rate schedule (particle `k` is born at `k / rate`), so the live set is the newest window of indices; only the newest `effective cap` are visited and older ones are dropped, never queued. Every particle expires by construction after its lifetime; no history, queue or offscreen target exists.
- Particle content: start cell, drift velocity (at most 4 cells/s per axis) and glyph come from a SplitMix64 stream keyed by seed and particle index; off-grid particles are skipped, so no out-of-bounds cell is written. Fade is linear in age scaled by alpha. The particle cell (white fg, transparent bg) is blended through `composite_cell` in `over` mode (declared glyph/color blend, no arbitrary shader).
- Font binding: glyphs (1..=16 visible characters) are validated against the active `GlyphTable` in `ParticleOverlayLookup::bind`; applying with another table is rejected (`GlyphTableMismatch`), so a font change requires re-binding and no stale glyph reference is drawn.
- Identity: disabled, zero emission, zero alpha, zero cap, global cap 0 and reduced motion return the input unchanged and account 0 bytes. Otherwise bytes are `cells x 12 + effective cap x 32`, checked against `Budget::max_frame_bytes` before allocation. Reduced motion never alters the saved seed or palette.
- Presets (`PARTICLE_OVERLAY_PRESETS`, tooltips included): `off` (reset value), `sparse` (10/s, 2 s lifetime, alpha 0.25, cap 64) and `reduced-motion` (no particles).
- Evidence: fixtures on 1x1, 4x4 and 240x68 grids over 600 steps check cap, expiry, bounds, font rebinding and reproducibility. No p95 timing, performance or GPU-tolerance claims are made.

### click-reactions contract (FX-004)

`click-reactions` is a first-party bounded operator at the `character-effect` stage (not a draft-v1 graph node, `CLICK_REACTIONS_DESCRIPTOR.is_graph_node == false`), implemented in `crates/ascii-scene/src/effects/click_reactions.rs`. `ClickReactions::step` runs once per fixed simulation step with the host-coalesced events; `ClickReactions::apply` is a pure function of `(state, input frame, time, reduced-motion flag, Budget)`, so wallpaper, preview and deterministic bake share it.

- Config (registry keys are consumed, not owned): mode `none|ripple|burst|reveal|pulse` (default `none`), `radius_cells` 1..=100 (15), `duration_ms` 50..=5000 (700), `strength` finite 0..=3 (0.6), `max_active` 1..=64 (8), `cooldown_ms` 0..=2000 (60), wheel reaction off by default. Malformed, nonfinite or out-of-range values are rejected before any allocation.
- Admission: only events the host marked `qualified` with a usable position create an instance; button choice and scope policy stay host-owned and no event is consumed or replayed. At most 32 events are considered per step, creation is rate-limited by the cooldown (simulation time), capped by `max_active` and by a global cap of 256 burst particles; excess events are dropped deterministically and counted, never simulated one by one. Burst particles are derived statelessly from a per-event seed (effect seed mixed with the event counter).
- Reactions: ripple is a character-space gather on an expanding ring (whole cells move, at most 3 cells); burst draws `*` particles flying outward; reveal restores the immutable input inside an expanding front (placeholder `.` ahead of it); pulse tints foreground colors toward a tint with a smooth attack/decay envelope. Instances expire at `duration_ms`, after which output equals the input exactly.
- Reduced motion: forces the pulse with duration at most 400 ms and strength at most 0.25 (single rise and fall, no alternation, glyphs unchanged); the flag is read every call and never alters the saved seed or palette.
- Feeds: an unavailable feed resets state (generation increments) and passes frames through; preview-only synthetic events are accepted without global capture and counted separately. `reset()` discards stale impulses on pause/lock/reattach.
- Resources: no history or offscreen target; the output frame plus one scratch frame (24 bytes per cell, 0 when idle or mode `none`) is checked against `Budget::max_frame_bytes` before allocation.
- Presets (`CLICK_REACTIONS_PRESETS`): `off`, `gentle-ripple` (15/700/0.6) and `reduced-motion-pulse` (10/300/0.2), with tooltips.
- Evidence: exact fixture cell hashes on 4x4, 240x68, 1x1 and 1x9 grids; no p95 timing or GPU claims are made.

### scanlines contract (FX-009)

`scanlines` is an optional pixel-space operator implemented in `crates/ascii-scene/src/effects/scanlines.rs` (stage `pixel-effect`, after rasterization). It never reads or writes character cells, so cell identity, glyph references and alpha are unaffected; wallpaper, preview and deterministic bake share the same pure function. It is not a glyph-space effect and adds no portable schema node.

- Config: `enabled` (default `false`) and `strength` (default `0.1`, finite, `0..=0.5`); anything else is rejected before any buffer is touched. DPI scale is `1..=800` percent.
- Line spacing: pitch is `max(2, round(2 * dpi_scale))` display pixels (2 px at 100%); the last `pitch / 2` rows of each period are darkened, keyed by absolute display row (`origin_y + y`) so resize and tiling keep phase.
- Darkening rule: RGB `out = (in * (256 - w) + 128) >> 8` with `w = round(strength * 256)` (0 at strength 0, 128 at 0.5). Alpha is preserved.
- Identity: disabled or strength 0 returns the buffer unchanged. The operator works in place: no history, no offscreen target, 0 extra bytes. Zero-size targets are a no-op; a length mismatch is rejected before any write.
- Presets: `off` (disabled, reset value) and `subtle` (enabled, 0.1) via `SCANLINES_PRESETS`; CFG owns persistence and UI binding. Reduced motion does not affect this operator (static, time-independent); saved seed/palette are never altered.
- No p95 timing or GPU-tolerance claims are made; output is an exact CPU function checked by fixtures. GPU shader parity (RND-001 pass) is not implemented here.

### Composite operator contract (FX-007)

`composite` is a first-party bounded character-space operator: slot 0 is the base, slot 1 the overlay, mode is `over`, `add` or `multiply`, and `opacity` is required in `0..=1` (nonfinite or out-of-range values are rejected at compile time, before any frame is allocated). It is not a pixel composite and does not claim to be a portable cell merge: it selects one glyph per cell and blends colors under the rules below. Implementation: `ascii_scene::composite_frames` (shared by wallpaper, preview and deterministic bake).

- Inputs must share one grid; the executor cache scope pins one font table. A different grid is a typed `InvalidConfiguration` error. Cross-font or cross-grid presentation uses render-layer composition (FX-013); foreign glyph indices are never interpreted and no glyph tables are merged.
- Colors are sRGBA8, straight alpha at frame boundaries and premultiplied inside the kernel. Opacity scales overlay alpha. Outputs are clamped to `0..=255` and premultiplied color never exceeds alpha.
- Glyph selection: the overlay glyph is selected when it is visible and its opacity-scaled glyph alpha is at least 128/255; glyphs are never mixed. `over` and `add` take the overlay glyph when selected, otherwise keep the base glyph and fg. `multiply` is color-only: the base glyph and alpha are always kept, so multiplying onto a transparent base is a no-op.
- Backgrounds: `over` is premultiplied source-over, `add` is a clamped premultiplied add, `multiply` is `base * (1 - a + a * overlay)`.
- Identity: opacity 0 and a blank overlay cell return the base cell exactly. The operator adds no history and no offscreen target; its cost is one output frame (already counted per node).
- Safe presets (`COMPOSITE_PRESETS`, reset = `over`): `over` at 1.0, `subtle-add` at 0.2, `multiply` at 0.5, each with a label and tooltip for the node descriptor.
- Evidence: `crates/ascii-scene/tests/composite.rs` holds 4x4 numeric fixtures and a 240x68, 600-step reproducibility run. No performance (p95) or GPU-tolerance claims are made; none were measured.

### glyph-substitution contract (FX-014)

`glyph-substitution` is an engine effect/preset at the character-effect stage, not a draft-v1 graph node (`GLYPH_SUBSTITUTION_DESCRIPTOR.is_graph_node == false`). It is implemented in `crates/ascii-scene/src/effects/glyph_substitution.rs` as a pure function of `(input frame, bound lookup, timeline time, reduced-motion flag, Budget)`, so wallpaper, preview and deterministic bake produce identical cells.

- Config (registry keys are consumed, not owned): `enabled` (default false), `probability` finite `0..=1` (default 0, milli-unit precision), an explicit replacement character set (at most 256 distinct characters; empty or duplicated sets are rejected for non-identity configs) and an independent `u32` seed. Invalid values are rejected before the output is allocated.
- Font binding: `GlyphSubstitutionLookup::bind` validates that every replacement is a glyph of the active `GlyphTable` and records its fingerprint. Applying with a different table is rejected (`GlyphTableMismatch`), so a font change must re-bind, which remaps or rejects the set before use. No stale glyph reference can reach the output.
- Selection: time is cut into 100 ms steps; each non-blank cell is replaced when a SplitMix64 draw over `(seed, step, cell index)` in `0..1000` is below `probability_milli`, using an independent draw to pick from the set. Probability 0 never replaces; probability 1 replaces every non-blank cell using only the validated set. Colors and blank cells are never changed.
- Identity: disabled or zero probability returns the input unchanged with no budget check. Otherwise the only logical allocation is the output frame (12 bytes per cell) checked against `Budget::max_frame_bytes` first. There is no history, queue or offscreen target.
- Reduced motion: pins the selection step to 0, so the substitution is static (no flicker); seed and palette are never altered.
- Presets (`GLYPH_SUBSTITUTION_PRESETS`): `identity` (probability 0, reset value), `subtle` (0.02), `reduced-motion` (0.02, frozen). Tooltips ship in the descriptors.
- Evidence: fixtures on 4x4 and 240x68 grids over 600 steps check exact identity, set membership, determinism, observed rate (about 50% at 0.5) and budget rejection. No p95 timing or GPU-tolerance claims are made; the output is a pure CPU function.

### vignette contract (FX-010)

`vignette` is a pixel-space operator (not a draft-v1 character-frame graph node) implemented in `crates/ascii-scene/src/effects/vignette.rs` and shared by wallpaper, preview and deterministic bake. It runs after glyph raster/compositing and before presentation-only passes; setting `effects.vignette` (CFG owns persistence and UI binding) is its strength.

- Config: `strength` is a finite number in `0..=1`, default `0`. NaN, infinities and out-of-range values are rejected before any allocation. Presets: `off` (0, reset value) and `gentle` (0.15); descriptors and tooltips are `VIGNETTE_DESCRIPTOR` / `VIGNETTE_PRESETS`.
- Rule: input is a tightly packed straight sRGBA8 raster. Pixel-center distance from the raster center is divided by the center-to-corner distance (aspect-aware, circular in pixels, corners at 1), `falloff = smoothstep(0.5, 1, d)`, and RGB is multiplied by `1 - strength * falloff` in Q8 fixed point (round half up). Alpha and palette data are never modified; the falloff is mirror-symmetric on both axes for wide and tall targets.
- Identity: strength 0 returns before touching the raster. The in-place API needs no history and no offscreen target (0 scratch bytes besides one `width` sized row table); the copying API's only allocation is the output raster (4 bytes per pixel).
- Budget: edges up to 16384 and at most 33,177,600 pixels (8K UHD); zero dimensions, a wrong buffer length and over-budget rasters are rejected with typed errors before allocation.
- Reduced motion does not affect this operator (stateless, time-independent); seed and palette are untouched.
- Evidence: fixtures on 4x4 and 240x68 over 600 repeated applications compare exact pinned FNV-1a hashes (CPU, deterministic IEEE basic operations plus `sqrt`). No GPU parity, p95 timing or performance claims are made.
### density-modulation contract (FX-016)

`density-modulation` is a unary character-space engine effect (not a v1 graph node; `DENSITY_MODULATION_DESCRIPTOR.is_graph_node == false`) at the character-effect stage, implemented in `crates/ascii-scene/src/effects/density_modulation.rs`. It is a pure function of `(input frame, DensityTable, config)`, so wallpaper, preview and deterministic bake produce identical cells. It is distinct from pre-conversion exposure: it only re-picks glyphs and never touches colors, alpha or geometry.

- Config (registry values consumed, not owned): `gain` finite `0..=2` (default 1), `bias` finite `-1..=1` (default 0); density is clamped to `0..=1`. Non-finite or out-of-range values are rejected before any allocation.
- Ordering: an explicit `DensityTable` (2..=256 unique non-control glyphs, least to most dense; default `" .:-=+*#%@"`). Missing/duplicate/too-short tables are a typed error, never ad-hoc font sorting.
- Rule: with `n` glyphs and index `i`, new index = `clamp(round_half_up((i*gain_milli + bias_milli*(n-1))/1000), 0, n-1)`. Blank cells and glyphs absent from the table are preserved, so output glyphs are always valid table members.
- Identity: gain 1 / bias 0 returns the input exactly. No history, no offscreen target; the only logical allocation is the output frame (12 bytes per cell, 0 when identity).
- Presets: `identity` (1, 0) and `subtle` (0.9, 0.05) via `DENSITY_MODULATION_PRESETS`; CFG owns persistence and UI binding. Reduced motion does not affect this stateless operator; saved seed/palette are never altered.
- No p95 timing or GPU-tolerance claims are made; fixtures compare exact cell hashes on 4x4 and 240x68 grids over 600 steps.

### pixel-noise contract (FX-011)

`pixel-noise` is an engine effect at the character-effect stage, not a draft-v1 graph node (`PIXEL_NOISE_DESCRIPTOR.is_graph_node == false`). It is implemented in `crates/ascii-scene/src/effects/pixel_noise.rs` and is a pure function of `(input frame, config, timeline time, reduced-motion flag, Budget)`, so wallpaper, preview and deterministic bake produce identical cells. It runs in the cell-color domain; no GPU pass is added and no GPU tolerance claim is made.

- Config (registry keys `effects.pixel_noise.*` are consumed, not owned): `enabled` (default false), `strength` finite `0..=0.5` (default 0, stored as milli-units) and an independent `u32` seed. Malformed, nonfinite or out-of-range values are rejected before any allocation.
- Noise: the timeline is cut into 30 steps per second (frame-rate independent). Per cell, one grain value in `-amp..=amp` (`amp = round(strength * 255)`, at most 128) comes from a stateless SplitMix64 mix of the derived noise seed, the step and the cell index. It is added to the fg RGB of non-blank cells and the bg RGB of cells with non-zero bg alpha, clamped to `0..=255`; glyphs and alpha are unchanged. Only the noise seed is used, so no scene random stream is advanced and nothing is queued or retained between frames.
- Identity: disabled or zero strength returns the input unchanged, with no budget check, history or offscreen target. Otherwise the only logical allocation is the output frame (12 bytes per cell) checked against `Budget::max_frame_bytes` before allocation.
- Reduced motion pins the step to 0 (a static grain); the saved seed and palette are never altered.
- Screenshot policy: `screenshot_noise(config, requested, time_ms)` disables noise unless explicitly requested and returns a `NoiseRecord { seed, time_ms, strength_milli }` for the capture record when noise is applied. No wall-clock or random-device entropy is used.
- Presets (`PIXEL_NOISE_PRESETS`): `off` (reset, used for deterministic screenshots), `subtle-grain` (0.05), `maximum` (0.5). Tooltips ship in the descriptors.
- Evidence: fixtures on 4x4 and 240x68 (plus 1x1 and 7x3) grids with 600-step hash reproducibility, bound/clamp checks and budget rejection; no p95 timing claims are made.

### bloom contract (FX-012)

`bloom` is a pixel-space engine effect (not a draft-v1 graph node: `BLOOM_DESCRIPTOR.is_graph_node == false`) implemented in `crates/ascii-scene/src/effects/bloom.rs`. It is a pure integer function of `(RGBA8 pixels, config, plan)`, so wallpaper, preview and deterministic bake share one reference. Stable pass order: `bright-pass -> blur (fine to coarse levels) -> combine`.

- Config (registry keys `effects.bloom.*` are consumed, not owned): `enabled` (default false) and `strength` finite `0..=2` (default 0.2, Q8 weight `round(strength*256)`). Nonfinite or out-of-range values, zero/oversized dimensions (max 16384) and levels outside 1..=4 are rejected before any allocation.
- Algorithm: bright pass at luma threshold 128, 2x2 box downsample per level plus a separable 3-tap blur, levels averaged, scaled by the weight and added to source RGB with saturation at 255. Alpha is preserved. SDR output only; HDR is not implied.
- Resources: three RGBA8 targets per level (raw, blur scratch, blurred), estimated by `BloomPlan::negotiate` before allocation and checked against `Budget` (source bytes vs `max_raster_bytes`, targets vs `max_frame_bytes`, work vs `max_work_units`). A budget miss steps down to fewer levels (cheaper effective profile) and returns `BudgetExceeded` if even one level does not fit. `BloomState` reuses one scratch buffer and frees it (`release`) when bloom becomes inactive.
- Identity: disabled or zero strength allocates no bloom-only target, keeps no history and returns the pixels unchanged.
- Capability: a presenter that cannot render bloom yields `BloomDisposition::Unsupported` (disclosed, no allocation, pixels untouched). The current presenter baseline creates no bloom target.
- Effective config: `BloomConfig::effective(reduced_motion, policy_disabled)` disables bloom for reduced motion or the adaptive optional-postprocessing policy without altering the requested strength, seed or palette.
- Presets (`BLOOM_PRESETS`): `off` (baseline) and `subtle` (enabled, 0.2), with tooltips.
- Evidence: `cargo test -p ascii-scene --test bloom -- --nocapture` replays 4x4 and 240x68 fixtures for 600 steps with exact hashes and prints extra bytes and p50/p95 per frame for the `cpu-reference` backend. A debug-build run on the Windows 11 development machine measured 240x68 at 64,440 extra bytes (3 levels), p50 about 9.9 ms and p95 about 15 ms (informational, unoptimised; not a performance claim).
- Not yet implemented: a GPU presenter bloom pass and its perceptual-tolerance/p95 evidence (no GPU presenter pass exists), and macOS/Linux evidence (deferred by user decision).
### color-waves contract (FX-018)

`color-waves` is a first-party bounded operator at the character-effect stage (`COLOR_WAVES_DESCRIPTOR.is_pixel_filter == false`), implemented in `crates/ascii-scene/src/effects/color_waves.rs`. It is a pure function of `(input frame, validated config, timeline time, reduced-motion flag, Budget)`, so wallpaper, preview and deterministic bake produce identical cells. Its position in the pass order is the caller's stable graph order; it is a palette modulation of character foreground color, not a pixel-space filter.

- Config (registry keys are consumed, not owned): `amplitude` finite `0..=1` (default 0), `frequency` finite `0..=20` turns across the grid width (default 1), `speed` finite `0..=10` turns per second (default .5), an approved palette of 1..=16 `#RRGGBBAA` colors and an independent `u32` seed. Malformed, nonfinite, out-of-range or oversized values are rejected (`InvalidConfiguration`) before the output is allocated.
- Wave: all apply-time math is fixed point (Q16 phase, triangle wave, piecewise-linear palette lookup, Q8 blend), so results are bit-reproducible across platforms. Phase = `x * frequency / columns + time * speed + seed offset (global + per-row jitter)`. Only timeline time is used, so equal times give equal colors at 20/30/60 FPS.
- Only foreground RGB of non-blank cells changes; glyph identity, foreground alpha, backgrounds and blank cells are preserved.
- Identity: amplitude 0 (or an all-transparent palette) returns the input unchanged with no budget check; speed 0 is time-invariant. Otherwise the only logical allocation is the output frame (12 bytes per cell) checked against `Budget::max_frame_bytes` first. No history, queue or offscreen target.
- Reduced motion pins time to 0 (static bands); the saved seed and palette are never altered.
- Presets (`COLOR_WAVES_PRESETS`): `identity` (amplitude 0, reset value), `gentle` (amplitude .1, frequency 1, speed .25), `reduced-motion` (gentle, speed 0). The gentle blend weight is at most 0.1, so per-channel change from the source is bounded (no full-screen high-contrast flashing). Tooltips ship in the descriptors; the palette is supplied by the caller.
- Evidence: `crates/ascii-scene/tests/color_waves.rs` covers identity, speed zero, frame-rate equivalence, bounds/invalid configs, budget, reduced motion, a pinned 4x4 golden cell hash and a 4x4 / 240x68 600-step reproducibility run. No p95 timing, peak-byte measurement or GPU-tolerance claims are made; none were measured (logical bytes are 12 per cell).

### window-reactions contract (FX-005)

`crates/ascii-scene/src/effects/window_reactions.rs` is the single window-aware operator shared by wallpaper, preview and deterministic bake. It runs at the `character-effect` stage in stable graph order, is not a draft-v1 graph node and owns no registry metadata (`settings_keys` is empty; the registry window keys are consumed).

- **Parameters:** window mode `none`/`avoid`/`wake`/`edge-glow` (default `none`), `margin_cells` 0..32 (default 2), `strength` finite 0..5 (default 0.5) and `decay_ms` 0..3000 (default 250). Unknown modes, non-finite or out-of-range values are rejected by `WindowReactionsConfig::parse` before any state is allocated. `open-close-ripple` and `focus-mood` are internal reviewed modes enabled only by `with_lifecycle_ripple` / `with_focus_mood`; they add no v1 parameters.
- **Safe presets:** `off` (all reactions off, reset value), `gentle-avoid` (margin 2, strength 0.5, decay 250 ms) and `subtle-edge-glow` (wallpaper-plane glow at the same values).
- **Inputs:** `WindowReactions::step` consumes WIN-001 obstacles already mapped to cell-space rectangles (negative origins and rectangles beyond the grid allowed) keyed by token plus generation, qualified lifecycle events and a focus flag. It never queries or manipulates windows and stores no title or content.
- **Distance and bounds:** at most 32 tracked rectangles, 16 events per step, 8 live ripples and a per-cell summed force clamp of 16 cells. Work per rectangle is limited to the rectangle inflated by `margin_cells` and clipped to the grid (a coarse spatial bin, not every cell against every window). The rounded distance for gaps `a >= b` is `a + b/2`. Forces displace by gathering from an immutable input snapshot with the source clamped into the grid, so no glyph is invented, deleted outside the gather rule or read out of bounds.
- **Modes:** `avoid` pushes glyphs outward with a linear falloff (ceil of `strength * falloff`, so a nonzero strength always moves at least one cell inside the margin). `wake` writes a bounded per-cell energy and direction field in the region a moved rectangle vacated (3 bytes per cell, allocated only for wake) and decays it linearly over `decay_ms`. `edge-glow` lifts only the foreground color of nonblank cells within the margin, at most half-way to white, and never moves glyphs. The ripple expands one ring per qualified open/close event over `decay_ms`; focus-mood dims the palette by at most 50 percent while a known focus state is "unfocused" and fades over `decay_ms`.
- **Storms and lifecycle:** a resize/move storm only replaces the latest rectangle of a slot and injects at most one swept region per slot per step. A destroyed window drops out at the next membership; a reused token with a new generation starts fresh and inherits no rectangle, wake or move. A workspace change (or feed resumption) rebuilds membership without move or lifecycle effects. An unavailable or stale feed decays influence linearly over `decay_ms` (immediately when 0) then clears; `Locked` clears every influence at once. A grid, resolution or font change goes through `set_grid`, which clears all influence. Occlusion and fullscreen arbitration stay in WIN/PWR.
- **Identity and resources:** mode `none` without internal modes, and strength 0, are the exact identity: no state, no wake field and no transient buffers are created. There is no history frame or offscreen target. Logical cost is 12 bytes per cell for the output frame plus 4 for the force field (avoid, wake, ripple), 1 for glow and 3 for wake, at most 19 bytes per cell, checked against the frame-bytes Budget before allocation. Reduced motion disables the displacement layers (avoid, wake, ripple) without touching the saved parameters, seed or palette; static glow and mood remain.
- **Evidence:** `cargo test -p ascii-scene --test window_reactions -- --nocapture` replays 4x4 and 240x68 fixtures for 600 steps across disabled, safe-preset, minimum, maximum and all-modes configurations, pins FNV-1a cell hashes (CPU, integer-only, reproducible) and prints retained bytes and p50/p95 per-step cost. A debug-build run on the Windows 11 development machine measured 240x68 maximum wake at 48,960 retained bytes, p50 about 1.6 ms and p95 about 1.8 ms, and all modes at p95 about 5 ms (informational, unoptimised; not a performance claim).
- **Not yet implemented:** the native WIN-to-cell mapping and host wiring of the live feed to this operator (host integration), GPU parity, and macOS/Linux evidence (deferred by user decision). Rounded and translucent windows remain estimates, not pixel-perfect obstacles.

### pointer-reactions contract (FX-003)

`pointer-reactions` is a first-party bounded `character-effect` operator (not a draft-v1 graph node: `POINTER_REACTIONS_DESCRIPTOR.is_graph_node == false`) implemented in `crates/ascii-scene/src/effects/pointer_reactions.rs`, so wallpaper, preview and deterministic bake share one reference. It consumes only the approved normalized latest pointer position that `PointerReactions` (INT-001) produced (`ReactionSample::from_step`); it enables no sensor and reads no native input.

- Config (registry keys are consumed, not owned): modes `none`/`attract`/`repel`/`parallax`/`reveal`, radius 0.5..100 cells (default 10), strength 0..5 (default 0.5), smoothing 0..1000 ms (default 80), max offset 0..32 cells (default 4). Proposed internal typed parameters, not new v1 fields: internal `magnetic` mode, `sim_hz` 1..120 (60), spring stiffness 1..500, friction 0..100, reveal hold 0..5000 ms and fade 1..5000 ms. Non-finite or out-of-range values are rejected by `PointerReactionsConfig::parse` before any state exists.
- Timing: physics advances only on fixed ticks of `1000 / sim_hz` ms, at most `MAX_CATCHUP_TICKS` (4) per update; the rest of a stall is dropped and counted. Every tick uses the latest sample, so a 1000 Hz feed and a coalesced track give identical cells. Focus acceleration and speed are clamped. Only IEEE basic arithmetic and `sqrt` are used.
- Modes: `attract`/`repel`/`magnetic` gather around a spring-smoothed focus (coincident focus and cell centre yields zero offset, never a division by zero); `parallax` shifts the whole frame by the smoothed pointer offset from centre, clamped to max offset even when the pointer leaves the output; `reveal` keeps the input immutable and lifts the foreground under a bounded brush mask (2 bytes per cell) that holds then fades, so a faded mask restores the exact base cells. Out-of-grid sources are blank.
- Pass-through: mode `none`, zero strength, zero offset (displacement modes), an unavailable or denied feed, unknown scope classification, and a grid change return the input unchanged and release all state. A teleport, output change, feed resume, stall or clear (`ReactionSample::reset`) snaps the focus, so no trail is interpolated across unrelated displays. `reset()` handles pause, lock and reattach.
- Reduced motion: displacement modes become identity (`apply(.., reduced_motion = true, ..)`); the reveal colour lift remains as the gentle alternative. Saved seed and palette are never changed.
- Resources: 12 bytes per cell for the output frame, plus 2 bytes per cell for the reveal mask only while a reveal is active; no history and no offscreen target; checked against `Budget::max_frame_bytes` before allocating. At 240x68 (16,320 cells) that is 195,840 bytes for displacement modes and 228,480 bytes for reveal.
- Presets (`POINTER_REACTIONS_PRESETS`, all but `off` opt-in): `off`, `gentle-attract` (radius 10, strength 0.5), `parallax` (max 2 cells, smoothing 120 ms), `local-reveal` (10-cell brush), each with a tooltip.
- Evidence: `cargo test -p ascii-scene --test pointer_reaction_effects` replays 4x4 and 240x68 fixtures for 600 steps and checks 1000 Hz coalescing, offset clamps, reveal restoration, pass-through, budget and invalid configs. No p95 or GPU claim is made.

## Ordering and state

Graph order is explicit, stable, and included in cache keys. A temporal effect owns history tagged by source generation, grid size, font table, and timeline epoch. Any incompatible change resets or migrates that history deliberately. Trail buffers must decay while active and be cleared on privacy/session boundaries.

### Character trails (implemented, FX-006)

`crates/ascii-scene/src/effects/trails.rs` is the single trail operator shared by wallpaper, preview and deterministic bake (the `trails` graph node calls it).

- **Parameters:** `decay` must be finite and within 0..0.99 (rejected at compile time otherwise, before any frame is allocated); registry defaults are `enabled=false`, `decay=0.8`. Safe preset: off; soft preset: decay 0.8.
- **Decay rule:** time is quantised to 60 fixed steps per second of active simulation time (frame-rate independent). With `factor = round(decay * 65536)`, each step maps alpha `a` to `(a * factor) >> 16` (truncating), for both foreground and background alpha. Alpha strictly decreases, so history cannot be immortal; a cell whose alphas reach 0 is blank and contributes nothing. `decay = 0` is the identity.
- **History validity:** history is tagged by source generation, grid, font fingerprint and timeline epoch. Any change, a seek backwards in time, or a gap of 1024 or more steps clears it before the first incompatible frame. `SceneExecutor::lock()` (and `invalidate()`) clear all history at privacy/session lock boundaries.
- **Resources:** disabled, zero-decay and reduced-motion (`TrailConfig::effective(true)`, which leaves the saved decay untouched) configurations create no history. When enabled, one retained frame per trails node is counted in the compile-time cost estimate.
- **Pointer trail:** `PointerTrail` is a ring buffer (capacity 1..=256, lifetime up to 10 s, spacing and teleport distance in cells, opacity 0..1). Samples closer than the spacing are dropped, a jump beyond the teleport distance or a time reversal restarts interpolation, and callers use `reset()` when a feed resumes. Stamping writes only blank in-bounds cells. A disabled trail allocates nothing.
- **Evidence:** `cargo test -p ascii-scene --test trails -- --nocapture` replays 4x4 and 240x68 fixtures for 600 steps and prints peak history bytes and p50/p95 per-frame cost. A debug-build run on the Windows 11 development machine measured 240x68 soft trails at 195,840 retained bytes, p50 about 0.35 ms and p95 about 0.8 ms (informational, unoptimised; not a performance claim). Output is CPU/integer so cell hashes are exactly reproducible.
- **Not yet implemented:** the executor does not skip decoding of hidden zero-contribution sources solely for trails (no such scheduling layer exists yet), and macOS/Linux evidence (deferred by user decision). Live pointer feeds into the `pointer-force` node are implemented (see below).

### Live reaction nodes (implemented, FX-001)

`crates/ascii-scene/src/reaction_nodes.rs` runs the three draft-v1 reaction nodes on the bounded effect operators above: `pointer-force` on the pointer-reactions operator (FX-003), `click-ripple` on click-reactions (FX-004) and `window-avoid` on window-reactions (FX-005). Node parameters are converted once at compile time into the operators' validated configurations; out-of-range values fail compilation before allocation.

- **Feeds:** `SceneExecutor::execute_with_feeds` takes `ReactionFeeds` (pointer sample, qualified click events, window obstacles and lifecycle events, reduced motion). The host passes only data the consent gate admitted and, for clicks, the reaction-scope policy qualified (INT-002/INT-005). Feeds are plain values: no callback, handle or event flows back to the host, and packages cannot supply bindings.
- **Missing-feed pass-through:** a node whose feed is absent copies its input exactly and drops all retained interaction state, so revoking consent never leaves a stale impulse or ripple. `execute` is `execute_with_feeds(ReactionFeeds::NONE)`. `clear_reactions()` drops only reaction state (consent or scope change); `lock()` clears it with trail history.
- **Accounting:** `live_reactions()` and `reaction_bytes()` report retained state; the compile-time estimate counts each reaction node's frame-sized state.
- **Defaults:** `window-avoid` decays over `WINDOW_AVOID_DECAY_MS` (250 ms); `click-ripple` uses a 60 ms cooldown and at most 8 simultaneous ripples.
- **Evidence:** `cargo test -p ascii-scene --test reaction_nodes` covers attract/repel displacement, missing-feed pass-through and state release, ripple bounds and cooldown, window avoidance and decay, reduced motion and determinism across identical feed sequences.

### Bundled source adapters (implemented, FX-001)

`crates/ascii-scene/src/bundled_sources.rs` provides `BundledSources`, the `FrameSourceProvider` that binds every zero-input source node of a compiled scene to engine work.

- **Generators:** `matrix-rain`, `starfield`, `waves`, `noise-field`, `cube-wireframe`, `event-horizon` and `event-horizon-v2` run the first-party generators through the bounded `SceneRuntime`, configured from the node's registry-validated parameters. Generator state is a deterministic function of the execution time sequence: it advances an exact number of fixed steps. A grid or seed change, time running backwards, or a forward jump beyond `MAX_SOURCE_CATCH_UP_STEPS` (600) rebuilds the generator at that time, so a seek never runs unbounded catch-up.
- **Raster sources:** `image-source` and `video-source` run the shared stage-cached `ascii_convert::ConversionPipeline` over rasters the host already approved and decoded. The graph passes only the manifest's opaque asset handle; the adapter asks the host's `RasterAssets` for it and never opens a file, socket or decoder. `ApprovedRasterAssets` is bounded to 64 assets, 256 MiB of pixels and 4,096 frames per video; each raster node's stage cache retains at most 64 MiB. `NoRasterAssets` refuses every raster request with a typed error.
- **Presentation viewport:** `BundledSources::set_viewport` attaches the physical viewport the executed grid fills (MON-004). Every generator then runs on its hosted, aspect-correct layout (for example a starfield's cover frame reaches the outer columns of a wide grid) instead of legacy cell space. Changing the viewport releases the prepared generators so they rebuild at the next execution; a viewport whose implied cell aspect the scene layer rejects fails that execution and holds nothing.
- **Evidence:** `cargo test -p ascii-scene --test bundled_sources` checks every generator kind against its direct `SceneRuntime` output, determinism and seek rebuilds, raster conversion through the shared pipeline, unknown and unapproved handles, store bounds, cancellation, and the hosted viewport (`viewport_switches_generators_to_the_hosted_layout`).

### Package scene previews (`scene_preview` example)

`cargo run --release -p ascii-render --example scene_preview -- --out <dir> --scene <scene.json> [--layout wide|portrait|<columns>x<rows>] [--step <n>] [--fps <n>] [--warmup <seconds>]` renders any validated package scene graph through this exact path: the shared validator and graph checks, `compile_scene`, `SceneExecutor` and `BundledSources` with a viewport of the grid's native cell size (8 x 16 pixel cells; `wide` is 200 x 56 cells, `portrait` 68 x 120). Generators catch up in bounded jumps of at most `MAX_SOURCE_CATCH_UP_STEPS`, then the final `--warmup` seconds play at the `--fps` presentation cadence, so trail and reaction state is what a viewer sees at `--step`. Reaction nodes receive no feed unless `--pointer <x>,<y>` or `--click <step>:<x>,<y>` supply one, so previews show the denied-feed pass-through. Transparent cells are flattened over the opaque `--background` (default black) and rasterized with the source-generated v2 cell font. The example prints the SHA-256 and size of every written file and the executed frame's content hash; `Astraive/asciiwall-library` uses it to render and receipt its declarative recipe previews.

## Parameter binding

In v1, built-in reaction nodes own their parameterized signal mapping, and exposed UI controls refer only to the approved portable settings registry. There is no arbitrary graph-binding expression field in the v1 schema.

A later explicit binding schema may map approved signals through bounded scale, offset, clamp, easing, smoothing, and dead-zone operators. A pointer x coordinate could drive parallax or window-move speed could drive wave amplitude, subject to a safe maximum. That is an extension proposal, not an already specified portable v1 language.

Bindings declare a missing-signal fallback, such as zero force or a slow autonomous oscillation. A requested optional capability must not turn into an automatic permission prompt or a silent fallback to broad capture.

## Resource accounting

The graph compiler estimates intermediate textures, buffer counts, work per cell, particles, and history size. It rejects impossible dimensions and warns when the selected quality profile cannot fit the declared budget. Runtime monitors actual cost and can reduce only settings explicitly marked adaptive. It must not silently alter artistic constants such as palette or random seed.

## Extensibility

New node types require engine support, a versioned parameter schema, deterministic tests, resource limits, and reduced-motion behavior. A future plugin system is a separate security project, not an unofficial escape hatch hidden in a JSON field.

## FX-015 design decision: versioned typed ports and bounded bindings

**Status: research proposal; not implemented or product-approved.** This decision does not change the stable v1 graph or authorize a new schema, node, feed, or runtime capability. Draft v1 continues to produce the documented character-frame contract: source conversion is internal, the fixed node registry and slot arities apply, the graph is a DAG, and allocations are accounted for before execution. The richer port types and binding syntax below are future-version candidates only.

### Proposed schema and capability boundary

Keep v1 `scene_version: "1.0"` closed and unchanged. A future schema may use a new major scene version (candidate `2.0`) and an explicit, reviewed capability declaration for each required extension. Capability identifiers are negotiated as a fixed set by the client; schema version alone does not imply that a particular port type or node is supported. The owner must define the final version/capability negotiation and compatibility policy before approval.

Each registered node would declare named input/output ports with a single explicit type, direction, and cardinality in its versioned engine-owned descriptor. An edge names source port, destination port, and destination slot. The compiler checks node kind and descriptor version, port existence/direction, exact type equality, cardinality, and required slots before allocating resources. There is no implicit raster-to-grid conversion, coercion, or wildcard `any` port. A conversion is a separately reviewed node with its own bounded cost, version, and deterministic fixtures. Node and port registries are fixed in the engine; package data selects a known entry and cannot extend the registry.

| Proposed value type | Meaning and allowed direct connection |
| --- | --- |
| `raster` | Bounded pixel image/surface; connects only to a raster input. |
| `character-grid` | Bounded character cells and their declared attributes; connects only to a character-grid input. |
| `scalar-field` | Bounded scalar samples with declared domain/range and grid dimensions; matching scalar-field descriptor only. |
| `vector-field` | Bounded vectors with declared coordinate space, units, domain and range; exact descriptor match only. |
| `impulse-stream` | Ordered, normalized events with declared event kind and a finite per-frame count; matching event stream only. |
| `palette` | Finite, ordered color entries and declared color space; matching palette descriptor only. |
| `presentation-layer` | Bounded, ordered output layers with explicit blend/color-space metadata; matching layer input only. |

| Output → input | raster | character-grid | scalar-field | vector-field | impulse-stream | palette | presentation-layer |
| --- | --- | --- | --- | --- | --- | --- | --- |
| raster | yes | no | no | no | no | no | no |
| character-grid | no | yes | no | no | no | no | no |
| scalar-field | no | no | yes | no | no | no | no |
| vector-field | no | no | no | yes | no | no | no |
| impulse-stream | no | no | no | no | yes | no | no |
| palette | no | no | no | no | no | yes | no |
| presentation-layer | no | no | no | no | no | no | yes |

| Candidate arity | Required inputs | Rejection rule |
| --- | --- | --- |
| Source/generator | 0 unless its fixed descriptor explicitly declares inputs | Reject unexpected incoming edges. |
| Unary | 1 matching input at the descriptor's slot | Reject missing, duplicate, extra, or type-mismatched slots. |
| Binary | 2 matching inputs at the descriptor's slots | Reject missing, duplicate, extra, or type-mismatched slots. |
| Conversion | Exactly its named descriptor inputs | Check each port; never infer a conversion. |

These are design recommendations pending approval; v1 continues to use only its current character-frame contract and slot rules.

The table is a type/arity compatibility decision, not a v2 schema. Every connection must also satisfy the fixed descriptor's arity: generators/sources have zero inputs unless registered otherwise; unary nodes have one matching input; a binary node has exactly two matching inputs in defined slots. A multi-port conversion uses separately named ports and an explicit descriptor, not relaxed equality.

### Registry, graph validation, and failure cases

Only engine-reviewed node descriptors are eligible. Each has a stable kind and descriptor version, closed typed parameters/ranges, port declarations, deterministic tests, cost model, reduced-motion policy, export behavior, and explicit ownership of any state. Validation rejects unknown node kinds or descriptor versions, unknown ports/fields, absent or duplicate required slots, incompatible port types, cycles, unreachable work, and any cost that cannot be accounted for. It must do so before allocating node buffers.

Rejection examples (illustrative, future typed-graph validator cases; not v1 fixtures):

- A `raster` source connected directly to a `character-grid` cell effect is a type error. Insert a registered bounded conversion or reject; never reinterpret buffer bytes.
- A `kind: "third-party-glow"` absent from the fixed registry is unknown, even if its parameter JSON looks valid.
- An ordinary edge cycle is rejected. This proposal admits no feedback node or cycle exception; a separate future reviewed decision must define any bounded-feedback node and its contract before an exception is considered.
- A history request with no finite frame/byte bound, or whose checked aggregate exceeds budget, is rejected before allocation.
- An expression string such as `"sin(x)"` is not a binding/operator or a node. Reject it as an unknown field/value and never parse or execute it.

Cycle analysis runs after graph expansion and before allocation. FX-015 admits no bounded-feedback node or cycle exception: v1 and proposed typed graphs remain DAGs. A separate future reviewed decision must define any bounded-feedback node, finite state dimensions, reset/generation rules, deterministic scheduling, and resource bounds before any exception is considered.

### Binding proposal and capability provenance

Proposed bindings are typed data, not expressions. A binding names one fixed, normalized signal source, an expected source type/range, a sequence of allow-listed operators, and one target parameter with an explicit type/range. Each operator has bounded inputs and output; clamp and target validation are mandatory after composition. Recommended candidate limits below are not existing contract guarantees and require owner approval:

| Item | Recommended candidate bound / behavior |
| --- | --- |
| Normalized pointer position | Scalar `x`/`y` in `[0,1]`; available only through an approved pointer-position feed. |
| Normalized window speed | Scalar magnitude in `[0,1]`; available only through an approved window-motion feed. |
| Scale / offset | Finite coefficients, each in `[-8,8]`; reject NaN/infinity and out-of-range serialized values. |
| Clamp | Finite explicit low/high in the target's declared range, low ≤ high; recommend target parallax `[-4,4]` cells and wave amplitude `[0,10]`. |
| Easing | One fixed enum (linear, smoothstep, ease-in, ease-out); no user-defined curve. |
| Smoothing | Bounded temporal state; recommend duration `[0,2000]` ms, reset on feed loss, source-generation change, disable, and privacy/session boundary. |
| Dead zone | Finite fraction in `[0,0.5]` of the declared normalized input domain. |
| Evaluation | At most one fixed operator of each kind in a declared ordered chain; recommend no more than 8 operations and one output per binding. |

Each binding also declares its signal and capability identity; permission requirement; source and target type/range; every operator parameter and range; final clamp; behavior when the signal is absent, stale, denied, or revoked; and whether bounded temporal state is used. Capability provenance comes from the host's approved capability registry and normalized feed, never from a package-provided device name or OS query. A package cannot request, broaden, or trigger permission. If unavailable, the proposed default is a declared neutral value (zero-force/zero-offset); the node passes through or uses only a separately declared deterministic autonomous mode. Required-feed policy, consent UI, and the exact stale/revoked distinction remain owner decisions. Binding evaluation must not silently substitute a more sensitive feed.

Illustrative binding contracts (future-version proposals, not accepted v1 syntax):

- Pointer `x`, source range `[0,1]`, approved pointer-position capability → bounded parallax target `[-4,4]` cells using scale `8`, offset `-4`, clamp `[-4,4]`; missing, denied, stale, or revoked feed yields zero offset/pass-through. No prompt or broader pointer capture is implied.
- Window speed, normalized source range `[0,1]`, approved window-motion capability → wave-amplitude target `[0,10]` using scale `10` and clamp `[0,10]`; missing, denied, stale, or revoked feed uses the declared static base amplitude. No window geometry or other capability may be inferred from this scalar.

These examples distinguish bindings from existing built-in v1 reaction mappings, whose node owns its mapping, and from portable settings-registry references, which remain data references rather than signal expressions.

### Determinism, bounded resources, and lifecycle

For a future implementation, validation and resource planning precede allocation. Use checked arithmetic for dimensions, sample counts, per-node and aggregate bytes/work, event counts, and history. Overflow, unknown cost, or budget excess rejects the candidate graph; never wrap, allocate first, or silently reduce artistic constants. Reuse bounded buffers where practical. A node explicitly owns state, identifies its maximum bytes/frames, creation generation, reset conditions, and retirement point. Retire its resources only after its final output contribution; generation or dimension changes invalidate/migrate state according to a fixed reviewed rule. Histories have finite declared horizons and storage caps.

Deterministic fixtures should pin descriptor/version, seed, dimensions, normalized input events, timeline, and expected outputs. Test accepted boundary values and one-step-outside rejection, type/arity errors, missing/revoked feeds, checked-overflow and aggregate-budget rejection, graph cycles, state reset, and repeated-run identity. Any GPU tolerance must be documented per backend rather than presented as exact CPU identity.

Each new node declares reduced-motion and export semantics before registry admission. Reduced motion disables or caps motion/state according to a reviewed node-specific deterministic rule and must not activate another feed. Export uses the same declared graph semantics and bounded inputs; unavailable live capabilities resolve to the declared neutral/base behavior. No node may turn export into OS observation, permission prompts, network/file I/O, or an unbounded live dependency.

### Extensibility and effect-family classification

| Candidate family or effect | Proposed route | Boundary |
| --- | --- | --- |
| New raster/grid conversion or mixed-space effect | Feature-versioned capability plus reviewed node extension | Publish only with explicit typed ports, schema negotiation, deterministic fixtures, and checked cost. |
| New scalar/vector/impulse generator or field operation | Node extension | Fixed kind, versioned closed parameters, exact port types and bounded state/cost. |
| New palette transformation | Node extension | Fixed palette input/output descriptor and finite entry/cost bounds. |
| Presentation compositing/layer operation | Feature-versioned capability and node extension | Layer order/blend/color-space semantics must be explicit; no implicit presentation socket. |
| Additional procedural scene family that can be represented by existing v1 nodes | Feature-versioned scene preset, if it needs only existing registry semantics | Do not imply a new node or typed port; v1 remains exactly as specified. |
| Procedural family requiring new math, state, or port semantics | Node extension, advertised by a feature version | Reviewed engine implementation and descriptor required; arbitrary formulas are not portable. |
| Effect whose semantics cannot be represented portably or supported by a client | Baked fallback | Ship as bounded ordinary source media under source/media licensing and limits; do not disguise executable behavior as an asset. |

This classification is a recommendation per proposed effect, not approval of any family. A required unsupported feature must fail closed with a clear compatibility error; never silently reinterpret, partially execute, or downgrade into v1.

### Approval and unresolved product choices

**Decision record: proposed for review; no implementation, measured native limitation, or product approval is claimed.** Open decisions for the contract owner include: final major-version/capability negotiation shape and identifiers; whether to support all seven proposed port types and any conversion nodes; exact numeric bounds and operator ordering/chain limits; required-versus-optional feed behavior and stale-feed policy; whether a separate future decision should consider bounded feedback at all; resource budgets and export/reduced-motion behavior per node; and feature-version versus baked-fallback choice for each future family. Until these are resolved and approved, draft v1 alone is conforming and native limitations remain unverified where not measured.

### Migration and unsupported clients

The package/schema document records a future-version valid migration sketch and invalid v1 rejection examples. Compatibility policy: a client missing a required schema version or required typed-port/binding capability rejects the package without executing it or changing the active scene. A client may omit an optional extension only when the package explicitly declares a reviewed fallback with equivalent safe behavior; no client may silently downgrade, strip required semantics, or treat extension data as v1 fields. Migration to v1 is allowed only by an author/editor that rewrites the graph into supported v1 nodes or bakes the effect and then validates the resulting v1 document. No automatic lossy conversion is implied.

## SCN-011 compatibility decision: mathematical generators

**Design proposal only; no mathematical generator is implemented by this decision.** The current scene schema is `scene_version: "1.0"` with a fixed `kind` registry, closed node/parameter objects, and explicit slots. The existing `waves` and `noise-field` kinds are data-selected built-ins, not expression interpreters. The proposed `radial-wave` and `saddle-field` families described in [procedural scenes](procedural-scenes.md#scn-011-design-proposal-finite-mathematical-fields) require a versioned extension; they must not be inferred as capabilities of v1.

These deliberately invalid v1 fragments demonstrate the compatibility boundary:

```json
{
  "scene_version": "1.0",
  "seed": 1,
  "nodes": [{
    "id": "math",
    "kind": "math",
    "params": { "expression": "sin(x / 0)" }
  }],
  "output": "math"
}
```

Reject: `math` is not a v1 built-in kind, and `expression` is not a parameter in any registered node. Do not parse, evaluate, download, compile, or execute the string; it is data that fails schema/registry validation.

```json
{
  "scene_version": "1.0",
  "seed": 1,
  "nodes": [{
    "id": "field",
    "kind": "waves",
    "params": {
      "amplitude": 1,
      "frequency": 1,
      "speed": 0,
      "color": "#ffffffff"
    },
    "ports": { "output": "scalar-field" }
  }],
  "output": "field"
}
```

Reject: `ports` is an unknown node property. A client cannot add a typed scalar-field output or redefine graph typing through extra JSON fields; v1 keeps its fixed node registry, arity, and character-frame output contract.

```json
{
  "scene_version": "1.0",
  "seed": 1,
  "nodes": [{
    "id": "custom",
    "kind": "waves",
    "params": {
      "amplitude": 1,
      "frequency": 1,
      "speed": 0,
      "color": "#ffffffff",
      "callback": "https://example.invalid/generator"
    }
  }],
  "output": "custom"
}
```

Reject: `callback` is not a waves parameter, and URI/callback fields confer no execution rights. Packages may not supply code, shaders, callbacks, or network references for generator execution.

For any future extension, negotiate an explicit schema/feature version and accept only named reviewed built-ins with closed typed parameters; unsupported required features fail closed. It must add schema rejection cases for unknown kinds, fields, ports and expression-like payloads, plus deterministic fixtures and measured resource bounds before claiming conformance. These examples describe expected v1 rejection, not test output from an implementation or proof that unimplemented extension candidates run.
