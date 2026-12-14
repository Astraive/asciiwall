# Responsive scene layout reference (MON-004)

Live scenes are laid out like a web page: they are written once and adapt to every output, whatever its resolution, aspect, orientation or DPI. This page is a small CSS-style reference for the engine layout layer. It covers viewports, length units, `clamp()`, `object-fit`/`object-position`, media queries and breakpoints, and how the live path plans grids and reflows.

The code is the source of truth:

| Part | Code |
| --- | --- |
| Viewport, units, clamp, fit/anchor, media queries, world frames | [`crates/ascii-scene/src/viewport.rs`](../../crates/ascii-scene/src/viewport.rs) |
| Scene 1.3 `layout` documents to policy and breakpoints | [`crates/ascii-scene/src/layout_document.rs`](../../crates/ascii-scene/src/layout_document.rs), [`crates/ascii-package/src/scene_layout.rs`](../../crates/ascii-package/src/scene_layout.rs) |
| Grid planning, tier caps, tier ladder, re-layout debouncing | [`crates/ascii-runtime/src/responsive.rs`](../../crates/ascii-runtime/src/responsive.rs) |
| One output's plan, scene and pacing | [`crates/ascii-runtime/src/live_output.rs`](../../crates/ascii-runtime/src/live_output.rs) |
| Live scene catalogue and glyph ramp | [`crates/ascii-scene/src/live.rs`](../../crates/ascii-scene/src/live.rs) |

The document format (`scene_version` `1.3`, the `layout` object, its limits and validation errors) is specified in the [scene schema](../package/scene-schema.md#scene-13-declarative-responsive-layout-mon-004). This page explains what the values mean once the engine resolves them.

## The viewport

A host attaches a `SceneViewport` to `SceneDimensions::with_viewport`. It carries:

- the physical pixel size the grid fills (`width_px`, `height_px`, each 1..16384);
- the DPI scale in percent (50..500; 100% is 96 DPI);
- safe-area insets (the monitor's work area: taskbars and docked bars are outside it);
- the derived orientation (`landscape`, `portrait` or `square`) and aspect (width / height).

A scene builds a `Layout` from its dimensions (`Layout::for_table`) and works in **physical pixels**, never raw cells. Physical pixels are square, so geometry that is round in pixels is round on screen whatever the cell shape.

Without a host viewport (still exports, thumbnails, existing goldens), the grid is assumed to be shown at the glyph table's native cell size and 100% scale. That is exactly how exports rasterize it, so the same scene code is correct for live wallpapers, previews and exports, and output without a viewport is bit-for-bit what it was before MON-004.

## Length units

Every `Length` resolves to physical pixels. Parse syntax is `<number><unit>`, for example `30vmin`, `2.5rem`, `12px`, `40%`, `8cells`.

| Unit | CSS analogue | Resolves to |
| --- | --- | --- |
| `px` | device pixel | physical pixels |
| `dp` | CSS `px` on a high-DPI screen | `value * scale` (DPI-independent pixels) |
| `vw` / `vh` | `vw` / `vh` | percent of the viewport width / height |
| `vmin` / `vmax` | `vmin` / `vmax` | percent of the shorter / longer viewport side |
| `rem` | `rem` (line height) | multiples of the cell height |
| `cells` (`cell`) | none | isotropic: multiples of the cell height; on an axis: multiples of that axis' cell pitch |
| `%` | `%` of the container | isotropic: percent of the safe area's shorter side; on an axis: percent of the safe area on that axis |

`Layout::resolve` is the isotropic resolver, for radii, spacing and speeds. `Layout::resolve_x` and `Layout::resolve_y` resolve horizontal and vertical lengths; they differ only for `cells` and `%`.

Rules of thumb:

- Size round subjects in `vmin` or isotropic `%`, never in `vw` or `vh`. A radius of `30vmin` is round and fits on a 16:9, a 21:9 and a 9:16 screen alike.
- Use `dp` for things that should look the same physical size at 100% and 200% scale (outlines, pointer radii).
- Use `rem` and `cells` when a size must line up with the text grid (one row of padding, a two-cell gutter).

## `clamp()`: fluid sizes

`Fluid::clamp(min, preferred, max)` is CSS `clamp()`. `Layout::fluid` resolves all three lengths isotropically and returns `preferred`, clamped to `[min, max]`. If `max` resolves below `min`, `min` wins, as in CSS.

```rust
// A shadow radius that tracks the screen but never gets tiny or huge.
let radius = layout.fluid(Fluid::clamp(Length::Rem(4.0), Length::Vmin(22.0), Length::Dp(900.0)));
```

Use `clamp()` for densities as well as sizes. For example, a star count can be derived from a clamped spacing, so an ultrawide screen gets more stars at the same visual density instead of the same stars stretched.

## `object-fit` and `object-position`: placing the subject

A scene declares a `SceneLayoutPolicy`: an `ObjectFit` and an `Anchor`. `Layout::place(intrinsic, fit, anchor)` places a subject box of the given intrinsic pixel size inside the **safe area**:

| `fit` | Box |
| --- | --- |
| `contain` | Largest box with the subject's aspect that fits (uniform scale). |
| `cover` | Smallest box with the subject's aspect that covers the safe area (uniform scale); the overflow is cropped. |
| `fill` | The safe area itself. The only non-uniform fit: never use it for round subjects. |
| `none` | The intrinsic size, unscaled. |
| `scale-down` | `none` or `contain`, whichever is smaller. |

The anchor positions the box in the remaining free space on each axis, like `object-position`: `start` (0%), `center` (50%), `end` (100%), or any percentage. When the box is larger than the safe area (`cover`), the same fraction decides which part is cropped: `cover` with a bottom anchor keeps the bottom edge visible.

Built-in policies:

| Policy | Used by |
| --- | --- |
| `CONTAIN_CENTER` | Event Horizon v1 and v2: the shadow is sized from the shorter safe side and centred. |
| `COVER_CENTER` | Field scenes (starfield, matrix, particles, waves, noise): the same density on any aspect. |
| `COVER_BOTTOM` | Fire and other horizon scenes: the base stays on the bottom edge. |

A scene 1.3 document can override the fit and anchor (`layout.fit`, `layout.anchor`); `document_layout` returns the effective policy.

## World frames

`SceneLayoutPolicy::frame(&layout)` places a square subject and returns its `WorldFrame`: an isotropic world centred on the placed box, where one unit is half the box's shorter side. World `x` grows right and `y` grows down, and both axes use the same pixel length per unit. Scenes evaluate their geometry in world units and map cells in (`cell_center`, `cell_to_world`) and pointer points in (`point_to_world`). A unit circle in the world is therefore a circle on screen.

With `contain`, the world's `[-1, 1]` square is fully visible. With `cover`, part of it is cropped; `WorldFrame::visible` returns the visible world rectangle, so field scenes can spawn content only where it can be seen.

## Media queries and breakpoints

A `MediaQuery` is a set of conditions; every condition that is present must hold (logical AND):

| Condition | Matches when |
| --- | --- |
| `min_aspect` / `max_aspect` | viewport width / height is at least / at most the value (inclusive) |
| `orientation` | the viewport is `landscape` or `portrait`; a square viewport matches both |
| `min_width` / `max_width` / `min_height` / `max_height` | the viewport size compared with an **absolute** length (`px`, `dp`, `rem`, `cells`) |
| `min_scale` / `max_scale` | the DPI scale (1.0 = 96 DPI) |

Viewport-relative units (`vw`, `vh`, `vmin`, `vmax`, `%`) never match in a query, because a query cannot measure the viewport in units of itself. The scene 1.3 validator rejects them outright.

A `Breakpoint` pairs a query with numeric parameter overrides, like one `@media` block. `Breakpoints::resolve(&layout, key, base)` walks the list in order and returns the last matching override for `key`, or `base` if none matches. Later matches win, like the CSS cascade. Non-finite override values are ignored.

```json
{
  "layout": {
    "fit": "contain",
    "breakpoints": [
      { "when": { "min_aspect": 2.0 }, "set": { "sky.count": 900 } },
      { "when": { "orientation": "portrait" }, "set": { "hole.horizon": 0.3 } }
    ]
  }
}
```

On a 3440x1440 screen (aspect 2.39) the first block sets `sky.count` to 900. On a 1080x1920 screen only the second matches. On a 1920x1080 screen neither matches, and the base parameters apply. Breakpoints select among values the schema already allows: overrides are checked against each parameter's bounds when the package is validated, and layout never reads pointer, window or system data.

Prefer breakpoints for **density and extent** changes (more stars on ultrawide, a larger shadow in portrait), not separate per-resolution presets.

## Grid planning on live outputs

The host does not pick a fixed grid. For each output, `plan_grid(output, font, profile)` chooses `(columns, rows)` so that:

1. **The grid fills the output exactly.** The cell pitch is `width / columns` by `height / rows`, so nothing is letterboxed or stretched by the presenter.
2. **Cells keep the font's proportions.** The pitch aspect stays within 1% of the font cell aspect where the caps allow it; the end-to-end tests accept at most 3%.
3. **Cells are never smaller than the font at the output's DPI scale**, and grow uniformly only when the profile's caps require it.
4. **The profile's caps hold:** at most `MAX_GRID_AXIS` (1024) cells on an axis and `MAX_GRID_CELLS` (65,536) in total, and:

| Profile | Column cap | Cell cap | Frame bytes at the cap (`cells * 16 * 3`) |
| --- | --- | --- | --- |
| Battery | 120 | 7,200 | 345,600 |
| Quiet | 160 | 12,800 | 614,400 |
| Balanced | 240 | 28,800 | 1,382,400 |
| Performance | 320 | 51,200 | 2,457,600 |

`tier_frame_bytes` is the presenter budget for a profile. A 4K output on Performance fits it, and the `responsive_live` tests check this for every live scene.

## Reflow

A re-layout is just a new viewport. No scene keeps per-resolution state.

- **Triggers:** resize, DPI change, rotation, hot-plug and work-area changes, reported as `DisplayChanges` flags. The desktop also polls every 500 ms as a fallback.
- **Debounce:** `RelayoutDebouncer` waits for 150 ms of quiet, and never more than 500 ms after the first change, before applying new metrics. A drag-resize or a DPI change therefore produces one re-layout, and frames never mix two layouts.
- **Pacing:** `TierLadder` steps down one profile (Performance, Balanced, Quiet, Battery) after three consecutive slow windows. It steps back up after a run of fast windows (at or below 60% of the deadline); after each failed recovery the required run doubles, up to a bound.
- **Per output:** `LiveOutput` owns one output's plan, scene instance, debouncer and ladder. Each monitor gets its own aspect-correct grid, and pointer data reaches only the output under the pointer, and only while observer consent is on.

## Testing a responsive scene

- `crates/ascii-scene/tests/support/generated_viewports.rs` generates viewports from 640x480 to 7680x4320, with aspects from 9:21 to 32:9 and scales from 100% to 300%. Every scene test runs over them.
- `crates/ascii-runtime/tests/responsive_layout.rs` covers grid plans, caps, the ladder and the debouncer.
- `crates/ascii-render/tests/responsive_live.rs` runs the whole live path (output metrics, plan, scene, frame, viewport raster):
  - generated outputs fill the screen without stretching and within budget;
  - the Event Horizon shadow is round within ±3% and centred from 1366x768 to 3840x2160 and at 1080x1920;
  - 4K frames fit the presenter budget;
  - two goldens cover a landscape and a portrait plan.
- `cargo run --release -p ascii-render --example live_scene_gallery -- --out <dir>` writes PNGs through the same path. Add `--legacy` for the old fixed 120x68 stretched grid, and `--pointer x,y` (normalized) to render the pointer reactions.
