# Original Rust ASCII conversion pipeline

## End-to-end contract

```text
bounded decode -> orientation/color normalization -> fit/crop
  -> sampling grid -> cell descriptors -> candidate glyph matching
  -> foreground/background solution -> optional dithering
  -> temporal stabilization -> AsciiFrame -> renderer/exporter
```

Image codecs supply pixels; our code owns sampling, descriptors, matching, color selection, and stabilization. The converter is callable without a desktop, GPU, tray, network connection, or UI. The CPU implementation is the initial correctness reference for later acceleration.

## Grid geometry

For full-raster column sizing, let the source aspect ratio be `W/H` and the measured character-cell aspect be `cw/ch`; for a chosen column count `C`, select `R = round-half-up(C * H/W * cw/ch)` rows using exact integer arithmetic and reject a zero-row result. Custom-crop column sizing uses the selected crop's aspect instead of the full raster and rounds the computed nonnegative floating-point row count to the nearest integer, with exact half ties rounded up. A representable value immediately below a half tie rounds down; a zero-row result is rejected. For a fixed pixel surface, floor width and height by the measured cell dimensions; unused right/bottom pixels stay outside the output grid and transform. A 1920x1080 source, 240 columns and 8x16 cells produce exactly 68 rows.

Measure actual glyph advance and line height; do not assume characters are square. Font changes can alter grid geometry and invalidate descriptor/cache data. One published fit transform maps source and display pixel-edge coordinates for conversion, preview consumers, and pointer consumers; contain letterboxes and source points outside cover/custom-crop regions are explicitly rejected by the inverse mapping.

## Analysis stages

Normalize orientation, alpha interpretation, color transfer, and range first; apply the shared contain/cover/custom-crop transform next, before any artistic adjustment. Box sampling is the explainable baseline and integrates normalized pixel-square overlap weights over each actual destination-cell or subcell footprint in linear light. To preserve narrow quality-patch subdivisions at large or fractional crop origins, keep subinterval starts and positive spans separate and measure pixel overlap relative to the crop's integer source-pixel origin. Normalize overlap independently per axis before multiplication so subnormal footprints do not require representable absolute 2D area. Fractional source-pixel edges contribute proportionally; areas outside a contain content rectangle contribute the configured background, and crop right/bottom edges are exclusive. No sample reads outside the normalized source. Nearest sampling chooses the pixel containing the inverse-mapped sample center using floor boundaries, with exact source right/bottom edges assigned to the final pixel; CNV-003 proposes no alternate reconstruction filter.

Optional quality patches contain validated row-major per-cell linear-luminance samples (each dimension 1–64, at most 4096 values per cell) and mean-luminance/mean-absolute finite-difference descriptors. The stable sampling identity includes resolved source/display geometry, grid and cell dimensions, filter, and patch dimensions. The aggregate operation preflights normalized/input/patch byte bounds and total normalization, matching, sampling, patch-initialization/descriptor, and frame-validation work before allocating patch or output storage.

Use `StructuralScratch::shortlist_sampled_cell` to rank a cell from a detailed conversion without
copying its samples. It uses the conversion's `SamplingIdentity` and charges the entire live
quality-patch store, candidate scratch, and any palette borrowed by the settings against one
raster-byte ceiling. The ASCII frame uses the independent frame-byte ceiling; the temporary
normalized raster and color samples are no longer live. Deduct any other raster storage the
caller retains, such as the source. The shortlist combines description, area integration, and scoring work
and releases its scratch on errors or cancellation without publishing partial candidates.
For independent patch slices, `StructuralDescriptor::from_luminance` and
`StructuralScratch::shortlist` are the lower-level entry points; the caller accounts for the
borrowed patch owner before passing a scratch budget.

`ascii_convert::convert_structural` composes that shortlist with candidate-specific RGB
reconstruction. The normalized objective combines reconstructed-pixel MSE, descriptor distance,
mean-coverage error, and an optional previous-glyph penalty; ties use glyph index and table position.
When CNV-005 color fitting is configured, the shared palette fitter resolves each shortlisted glyph's
own foreground/background pair and scores that exact reconstruction. A single preflight reserves
aggregate shortlist, per-candidate fit/reconstruction, sampling, normalization, and frame-validation
work before conversion starts.

`ascii_convert::preflight_sampling` returns the resolved grid, fit transform, and sampling identity
before conversion, so a caller can include the identity in a prospective cache lookup. It shares
density conversion's early checks for cancellation, glyph-table identity and count, raster
dimensions, orientation, format, alpha and color metadata, row-stride and extent arithmetic, fit
geometry, and per-operation frame-byte, aggregate raster-byte, and work limits.

Preflight does not read pixel contents, reserve shared normalized-raster resources, or allocate
conversion output. Normalization still checks the actual backing length, normalized allocation
layout, and pixel values, and reserves shared resources. Conversion performs sampling, matching,
and final frame validation. Sampling identity is only one component of a
[conversion cache key](../architecture/storage-and-cache.md#cache-identity); it does not identify
source contents, glyphs, colors, or pipeline versions.

`ascii_runtime::RasterToAsciiConsumer` accepts shared fit and filter settings and explicitly rejects
quality-patch requests because it does not retain or account for their buffers. It retains the
transform and sampling identity from the actual density conversion on `ConvertedFrame`. Consumers
can call
`output.transform().map_display_to_source(x, y)` with grid-local pixel-edge coordinates to map a
point back to the orientation-normalized source. The mapping rejects contain letterboxes and
unused right/bottom pixels on a fixed surface. The wrapper still holds the acknowledged source
lease and output-cell memory permit until drop. Its descriptor keeps the exact nanosecond
timestamp; the ASCII frame uses truncated microseconds and zero duration, since the descriptor has
no duration.

A fast mode uses calibrated glyph coverage. A quality mode shortlists masks by coverage and edge orientation, then minimizes bounded reconstruction error. A contour mode emphasizes structure and intentionally discards low-contrast texture; it must not be sold as universally more faithful.
Density matching is the fast coverage baseline. Structural matching shortlists masks by coverage, normalized gradients, and edge orientation, then reranks by reconstruction. Contour matching reuses the same normalized quality patches, calibrated glyph masks, and bounded structural shortlist before contour-weighted reranking. It emphasizes oriented silhouette edges and intentionally discards low-contrast texture; it is a structure/aesthetic tradeoff, not a universally more faithful mode.

### Contour mode (CNV-009)

`convert_contour` takes validated `ContourOptions`: a 1–4096 candidate cap no larger than the glyph repertoire; normalized `contrast_threshold` and `edge_threshold`; and tone, oriented-contour, and shape weights in `[0,1]` summing to one. Samples are normalized against the configured foreground/background luminance. Samples below the contrast threshold are treated as background, and gradients weaker than the edge threshold do not contribute to the contour descriptor. The thresholded contour orientation and calibrated coverage are compared against the top-K glyph shortlist; stable ties use score, font glyph index, and scalar.

The empty-background policy is explicit: a cell with no surviving thresholded edge emits the least-coverage glyph (then lowest glyph index), including uniform light, uniform dark, and suppressed faint-texture cells. This preserves flat-field backgrounds instead of replacing them with arbitrary repertoire characters. Output colors remain the caller's configured fixed foreground/background pair; palette fitting is not part of this mode.

`ContourIdentity` includes algorithm version, resolved sampling identity (fit/crop/grid/filter/patch), glyph-mask fingerprint, every threshold and weight, shortlist limit, foreground/background luminance and RGB, output dimensions, patch samples, and structural patch identities. Sampling work is given only the budget left after aggregate shortlist and reranking work is reserved. Scratch, output, cancellation and patch storage stay bounded by the supplied budget. Contour matching costs more than density because it samples retained per-cell patches, ranks the structural shortlist, and evaluates oriented edges; lower tone fidelity is expected where configured suppression removes texture.

For a matched comparison, use one synthetic source, font fingerprint, grid/cell geometry, crop/filter, fixed color pair and candidate budget in each mode. Report oriented-edge/silhouette agreement, raw tone reconstruction loss before and after thresholding, and measured runtime or checked work units separately; do not collapse these into a universal quality ranking. CNV-009's source-generated tests use the same synthetic mask, raster, grid and fixed color pair without external images or network access.

## Parallelism

Independent cell descriptors and candidate evaluation can be split across rows/tiles using a bounded pool. Error-diffusion dithering introduces order dependencies; do not parallelize it as though each pixel/cell were independent. Ordered dithering is a simpler deterministic parallel alternative.

The density path checks cancellation every 32 output cells, every 64 glyph candidates, and every 256 sampling/patch operations. It polls again immediately before output-cell allocation, and its aggregate work ceiling includes final frame-cell validation. Results carry the caller's original generation, frame and timing identity so stale conversions can be discarded after settings change.

## Numerical behavior

Density matching clamps normalized coverage to `[0, 1]` for either foreground/background polarity and resolves equal-distance glyphs by font glyph index, Unicode scalar, then stable table order. Reject empty/overflowing geometry and foreground/background colors that are indistinguishable by linear luminance or output sRGB8 encoding; check cancellation at bounded work intervals. Transform-edge checks account for local f64 coordinate precision while capping tolerance to a conservative fraction of the mapped extent, so narrow representable crops at large origins remain valid without accepting collapsed geometry. The initial implementation can use floating-point computation with tolerance-based GPU comparison; do not promise bit-identical output across all hardware.

## Required tests

A uniform patch produces the expected coverage order for both light-on-dark and dark-on-light styles. A circle stays circular under cell-aspect correction. Thin horizontal/vertical/diagonal lines favor appropriate masks in structural mode. Transparent edges do not produce dark halos. Hard scene cuts reset temporal history. Changing only a post-render tint must not trigger image decoding.

Structure-aware ASCII has published prior art; these stages are the project's proposed practical algorithm, not a claim to reproduce a particular paper exactly. [S39](../research/source-register.md#s39)
