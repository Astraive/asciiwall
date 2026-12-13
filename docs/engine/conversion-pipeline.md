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

### CLI and paired comparison (CNV-009)

`asciiwall convert --matcher contour [--contour-contrast 0.12] [--contour-edge 0.10]` runs the
shared `convert_contour` with tone/contour/shape weights `0.2/0.6/0.2` and a shortlist of
`min(8, glyph count)`. The mode rejects `--color source` (contour never fits palette colors), uses
the structural budget class, and reports progress as "matching image contours". The same command
accepts `--exposure`, `--contrast`, `--gamma`, `--saturation` and `--sharpen`, validated before
decoding. `standalone_convert::contour_matcher_and_adjustments_match_the_shared_engine_and_validate`
checks byte equality with direct engine exports.

`contour_matcher::paired_modes_compare_silhouette_tone_loss_texture_and_cost_on_one_grid` holds
one 64x48 synthetic raster (bar, post and faint checker texture; SHA-256
`0953a314b5f08eaf2a20c29cecb12b9f4dc331b2c3d26878cae6d286af9c586d`), one 8x12 generated table
(`" AB"`), the grid, fixed white-on-black colors and fixed-surface sampling constant across modes.
Cost is the smallest accepted work budget (deterministic reservation bound, not wall time):

| Mode | Silhouette error px | Cell tone loss | Texture-only cells drawn | Min work units |
| --- | ---: | ---: | ---: | ---: |
| density | 920 | 7.6993 | 18 | 6,944 |
| structural | 920 | 7.6993 | 18 | 160,960 |
| contour | 792 | 9.1895 | 0 | 121,024 |

Contour trades tone for structure on this fixture: it removes texture-only glyphs and reduces
silhouette error, at higher tone loss and higher cost than density. This is one controlled
synthetic case, not a universal quality ranking.

## Staged cache, preview and pointer mapping (CNV-003)

`ConversionPipeline::convert` owns decode-to-frame reuse for one consumer: the decode closure runs
only when the `SourceKey` changes, and the staged keys described in
[image preprocessing order](color-and-image-processing.md#image-preprocessing-order) decide which
of fit, adjustment and matching re-run. `PipelineOutput` and `DensityConversion` publish a
`GridMapping` built from the same `FitTransform`, grid and measured cell size used for sampling.
`GridMapping::locate(x, y)` returns `PointerTarget::Content { column, row, source_x, source_y }`,
`Letterbox { column, row }` or `Outside` with half-open cell ownership;
`cell_source_rect` and `source_to_cell` give preview consumers the source footprint of each cell
and the inverse. `ascii_runtime::raster_consumer::ConvertedFrame::locate_pointer` exposes it to
runtime consumers. Geometry evidence: `sampling_geometry` (fractional contain/cover/crop coverage
conservation, portrait/wide/1-pixel round trips, padded stride, budget preallocation rejection)
and `conversion_pipeline::pipeline_output_mapping_drives_pointer_hits_and_preview_regions`.

## Temporal structural conversion (CNV-010)

`TemporalStructuralConverter` integrates `TemporalScratch` into structural matching. Each frame is
matched independently; the previously published glyph is re-scored under the current frame with the
same reconstruction objective, and local motion per cell is
`min(1, (|d mean| + (|d dx| + |d dy|)/2) / motion_scale)` over consecutive patch descriptors. The
previous glyph is kept only while the winner's improvement is below
`maximum_threshold * weight * min(elapsed/1s, 1) * (1 - motion)`. Resets (cut, seek, source,
font/grid, decode discontinuity), fingerprint/geometry changes, backward or over-long time steps and
newer generations discard history; superseded generations fail with `Cancelled` before work, and
failed frames publish nothing. Weight zero is bit-exact with independent `convert_structural`.

Synthetic evidence (`cargo test -p ascii-convert --test temporal motion_response -- --nocapture`; reset and stale cases: `--test temporal reset_matrix`, `--test temporal stale_completion`, 8x4
grid, 8x12 cells, 30 fps, weight 1, threshold 1, motion scale 0.25):

| Sequence | Churn (independent -> temporal) | Reconstruction error | Max lag frames |
| --- | --- | --- | --- |
| noisy static | 277 -> 0 | 4,501,160 -> 4,523,252 (+0.5%) | noise flips suppressed |
| slow pan | 80 -> 80 | unchanged | 0 |
| fast detail | 736 -> 736 | unchanged | 0 |
| hard cut | 32 -> 32 | unchanged | 0 |

## Parallelism

Independent cell descriptors and candidate evaluation can be split across rows/tiles using a bounded pool. Error-diffusion dithering introduces order dependencies; do not parallelize it as though each pixel/cell were independent. Ordered dithering is a simpler deterministic parallel alternative.

### Bounded conversion workers (CNV-011)

`convert_density_workers` runs density conversion (including quality patches, original-palette
color fit and ordered dither) across a bounded worker pool. The grid is split into stable row
tiles (`WorkerOptions`: 1–64 workers, 1–64 rows per tile). The calling thread plus scoped helper
threads pull tiles from one queue and write disjoint row-major cell, patch-luminance and
descriptor slices. Every cell runs the same per-cell code as the serial converter
(`DensityCellContext::cell`), so output, patches and descriptors are identical for every worker
count and tile height. The immutable glyph table and normalized raster are borrowed by all
workers, never copied. Error-diffusion dithering and adjusted conversions are order dependent or
staged and run serially on one admitted worker.

`ConversionWorkerPool` is the clonable aggregate owner shared by concurrent previews. Before
allocating, a job reserves its output cells, quality patches, tile queue and glyph-table share
against one byte ceiling, plus a worker-slot count. Each worker's color-sample scratch comes from
the pool's idle buffers or a new reservation. Admission fails explicitly with
`BudgetExceeded(RasterBytes)` (bytes) or `BudgetExceeded(WorkUnits)` (no worker slot); a job is
never partially admitted. Idle scratch stays reserved for reuse until `trim`. `peak_bytes` never
exceeds the ceiling, and reservations return to baseline after success, failure or cancellation.

`GenerationController` owns the current generation. A job is rejected if its generation is
stale at admission. It checks cancellation and generation before every tile and every 32 cells,
so a superseded job stops within one tile per worker and releases its buffers. It checks again
before completion. Cancellation from any stage is reported as `Core(Cancelled)`.
`WorkerConversion::publish_if_current` serializes publication against `advance`, so only
current-generation results publish. Decode, preprocessing, matching and post-render tint stay
separate stages: tint never enqueues decode or matching (`ConversionPipeline`, see the
`conversion_pipeline` invalidation tests).

Evidence (Windows 11 x64 MSVC, rustc/Cargo 1.100.0; macOS/Linux deferred by user decision):
`cargo test -p ascii-convert --test conversion_worker generations -- --nocapture` (A superseded
while running, only B publishes, cancellation overrun 0 tiles against a bound of 4);
`... deterministic_pool` (6 modes x workers 1/2/3/8 x tile rows 1/3/64 equal serial, error
diffusion serialized); `... aggregate_budget` (explicit rejection, scratch reuse, failure recovery,
racing previews within the ceiling). Fixture SHA-256: `tests/conversion_worker.rs`
`3afb0147512a5ddb5b769c7d7dc4f13026776341cf396a5d9003d1c0e39e35e6`,
`tests/support/synthetic_font.rs`
`4209595b7463f09ba0e602010194e89c5e6a1c4f33cff86ffa6cf558b81a9b4d`.

The density path checks cancellation every 32 output cells, every 64 glyph candidates, and every 256 sampling/patch operations. It polls again immediately before output-cell allocation, and its aggregate work ceiling includes final frame-cell validation. Results carry the caller's original generation, frame and timing identity so stale conversions can be discarded after settings change.

## Numerical behavior

Density matching clamps normalized coverage to `[0, 1]` for either foreground/background polarity and resolves equal-distance glyphs by font glyph index, Unicode scalar, then stable table order. Reject empty/overflowing geometry and foreground/background colors that are indistinguishable by linear luminance or output sRGB8 encoding; check cancellation at bounded work intervals. Transform-edge checks account for local f64 coordinate precision while capping tolerance to a conservative fraction of the mapped extent, so narrow representable crops at large origins remain valid without accepting collapsed geometry. The initial implementation can use floating-point computation with tolerance-based GPU comparison; do not promise bit-identical output across all hardware.

## Required tests

A uniform patch produces the expected coverage order for both light-on-dark and dark-on-light styles. A circle stays circular under cell-aspect correction. Thin horizontal/vertical/diagonal lines favor appropriate masks in structural mode. Transparent edges do not produce dark halos. Hard scene cuts reset temporal history. Changing only a post-render tint must not trigger image decoding.

Structure-aware ASCII has published prior art; these stages are the project's proposed practical algorithm, not a claim to reproduce a particular paper exactly. [S39](../research/source-register.md#s39)
