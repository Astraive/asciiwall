# Wallpaper modes and editing capabilities

| Source kind | Runtime work | Editable glyphs/grid | Live reactions | Portable source | Main tradeoff |
| --- | --- | --- | --- | --- | --- |
| `scene` | simulation + rendering | Yes | Native graph events | Small declarative recipe | New scene types require engine support |
| `image` | decode + conversion on change | Yes | Character effects and overlays | Image plus recipe | Large images require bounds and color handling |
| `video` | decode + conversion + rendering | Yes | Effects after conversion | Local media plus recipe | CPU/GPU/energy load |
| `ascii-clip` | decompress + character playback | Glyph styling yes; original sampling no | Supported grid effects | Character frames plus glyph table | Storage size; fixed source grid |
| `rendered-video` | decode + raster presentation | No conversion-level editing | Raster effects and optional live overlays | Baked video | Font/grid/color detail is baked in |

## Representation capability matrix

Status of every row below is **intended, not implemented**. Each target has one owning ticket family and one phase (`M<n>` per the [roadmap](../roadmap.md)); a row is promoted only when that owner records evidence for a named environment.

| Source kind | Decoding / conversion / presentation cost | Editing controls available | Export targets | Source retention | Owner and phase |
| --- | --- | --- | --- | --- | --- |
| `scene` | No decode; bounded deterministic simulation (`SCN-001`) then glyph render; cost scales with grid and scene | All conversion-independent and character-layer controls; scene parameters | Package recipe; bake to `ascii-clip` or `rendered-video` | Recipe only (no media) | `SCN-*` / `RND-*`, M2 |
| `image` | Bounded PNG/JPEG decode (`IMG-001`) and conversion only on invalidation (`CNV-*`); presentation is event-driven | Full: font/grid, density, color, dither, structural matching, effects | Text/ANSI/PNG still, bake to clip or raster video, package | Original image plus recipe | `IMG-*` / `CNV-*`, M1 (density) and M4 (structural, color, dither) |
| `video` | Local-media decode (`VID-001`-`VID-006`), per-frame conversion and rendering; highest CPU/GPU/energy cost | Full, applied after conversion each frame | Bake to clip or raster video, package | Local media plus recipe | `VID-*`, M4 |
| `ascii-clip` | Decompress and play fixed character frames (`VID-007`-`VID-009`); no sampling | Glyph table, palette, and style only; grid effects that need a character layer | Clip, package | Character frames plus glyph table; fixed source grid | `VID-007`-`VID-009`, M4 |
| `rendered-video` | Decode and raster presentation only | Presentation controls only (crop, fit, opacity, tint, crossfade); baked controls are visible but disabled with a reason | Package, raster video | Baked video only | `VID-*`, `PKG-*`, M4/M6 |

Rules this matrix enforces:

- `rendered-video` never claims editable glyph/grid conversion. Controls such as `conversion.edge-strength` stay unavailable for it.
- A character clip keeps its fixed grid. Changing columns requires an explicit resample of the existing grid or a regenerate from a retained source; neither is presented as fresh image matching.
- A composite of a rendered-video base and a live overlay must identify, in the export preview, which layer responds structurally (only the overlay).
- Basic user-facing defaults are the small preset-driven subset; the advanced 172-key target in the [settings registry](../settings/settings-reference.md) is searchable and is not shown at first launch.

## Preserve meaning in the UI

A control is visible but disabled with a reason when the current source cannot support it. For example, `conversion.edge-strength` is unavailable for `rendered-video`; `presentation.tint` can remain available. A character clip may remap a glyph table or palette, but changing columns must either resample an existing grid explicitly or regenerate from a retained source. It is not equivalent to fresh image matching.

A composite wallpaper can contain a base rendered-video layer and a live cursor ripple layer. In that case only the overlay responds structurally; the base video cannot reconstruct missing glyph identities. State this in export previews.

## Switching execution strategy

The command `Bake` offers two targets: a character clip that preserves per-cell identities and a raster video that maximizes interoperability. A bake dialog records seed, time range, FPS, size, font fingerprint, conversion settings, and event replay policy. It warns when interactivity cannot be preserved.

Bake does not delete the project recipe. The creator can keep source plus baked alternative locally, but a shared package selects one primary source kind. Additional alternatives are a future schema extension, not a hidden version-one convention.

## Representation-independent effects

Opacity, crop, screen fit, global tint, and crossfade can operate on a composed frame. Character substitution, character displacement, per-cell palette changes, and glyph trails require a character layer. Window collision effects require a dynamic simulation or grid effect, regardless of whether the source was procedural or converted.

## Static versus idle

A static image is not automatically expensive just because it passes through a GPU renderer. Convert once, render when invalidated, and avoid an always-running frame timer. If the user enables a shimmer or pointer trail, that effect introduces time or event dependencies and legitimately wakes the renderer.

The static-image rule has one exception only: a shimmer, pointer trail, or other effect that adds a time or event dependency. Without such an effect there is no continuous timer, and the renderer sleeps between invalidations.
