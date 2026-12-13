# Color, alpha, image normalization, and quality

## Color semantics

Keep encoded sRGB, linear-light RGB, relative luminance, alpha, and output encoding distinct.
`ascii-convert` exposes typed `EncodedSrgb`, `LinearRgb`, `Luminance`, `Alpha`, and
`OutputEncoding` boundaries; its owned normalized pixels are linear-premultiplied RGBA. For
normalized encoded sRGB channel `c`, decode with `c/12.92` at and below the exact `0.04045`
breakpoint and `((c+0.055)/1.055)^2.4` above it. Inverse encoding uses `12.92*c` at and below
`0.0031308`, and `1.055*c^(1/2.4)-0.055` above it. The rounded standard breakpoints are tested for continuity within `1e-7` absolute channel value. Linear relative luminance is
`Y=0.2126R+0.7152G+0.0722B`. Physical transfer conversion happens once; user-selected artistic
gamma is a separate later effect and must not be folded into transfer decoding or applied twice.
The current explicit output encoding is SDR sRGB at 8 bits per channel.

Unknown source profile fields may use an sRGB assumption for SDR input, but normalization returns
a material `AssumedSrgbForUnknownProfile` warning. This is not HDR detection or full color
management: explicit PQ/HLG input returns a typed unsupported-HDR failure, and explicit Display-P3
or Rec. 2020 primaries return a typed unsupported-wide-gamut failure. There is no implicit tone map,
wide-gamut conversion, clipping, or complete ICC-profile claim. The convenience
`convert_density` API preserves its `Error::Unsupported(ColorDescription)` contract, but its
display text directs callers to provide SDR sRGB input; `convert_density_detailed` retains
the exact profile-specific normalization failure.

## Image preprocessing order

Decode within limits and apply display orientation once in the decoder; then interpret source color metadata and alpha, normalize transfer/range, select and publish one contain/cover/custom-crop transform, and resample. Apply artistic adjustments such as exposure, contrast, gamma, saturation, and edge emphasis only after fitting/resampling. The published source/display mapping is shared by sampling and any preview or pointer consumer, with letterbox and crop rejection derived from its exact rectangles rather than a second crop approximation. Distinguish physical color conversion from user-selected artistic distortion.

The portable `ascii-convert::apply_adjustments` operation consumes fitted row-major linear-light
RGB samples plus the caller's per-operation `Budget` and `CancellationToken`. It validates all
settings and geometry before allocation, accounts for the borrowed input extent and owned output
bytes, and charges work before processing. It applies exposure, contrast around 0.5, artistic power
gamma, saturation about linear luminance, and optional radius-one 3x3 unsharp emphasis, in that
order. Channels clamp to `[0,1]` after each stage. Exposure is bounded to `[-8,8]` stops; contrast
and saturation to `[0,4]`; artistic gamma to `[0.1,4]`; unsharp gain to `[0,1]`. Identity settings
return exact original sample values, including an explicitly selected zero edge gain. Zero gain
uses the no-edge work budget. Edge emphasis computes neighbors from the borrowed input and
allocates only the output frame; cancellation is polled at bounded sample intervals. Artistic gamma
is not physical sRGB transfer decoding. Edge halo remains possible; the deterministic edge fixtures
quantify the response against a no-enhancement baseline on synthetic transitions.

Conversion settings carry adjustments through `ConversionSettings::with_adjustments` (validated
up front; identity settings are stored as "none" and stay bit-exact with the unadjusted path). When
adjustments are present, density, structural, color-fit and contour conversion run this order:
normalize once -> fit/crop and area-resample onto a cell-aligned lattice (the least common multiple
of the matcher's patch dimensions and, for color/structural/contour, the glyph cell, capped at 256
per axis) -> adjust only the content portion of each lattice sample (letterbox background coverage
is unmixed before and remixed after, so contain letterboxes stay the configured background) ->
match glyphs on the adjusted lattice. Matching therefore consumes adjusted samples, and gamma is
applied after area averaging (a half-covered sample becomes `0.5^(1/gamma)`, not the average of
adjusted pixels). The conversion result reports `AdjustmentIdentity` (algorithm version plus
canonical settings) beside the sampling identity.

`ConversionPipeline` is the owning cache and invalidation boundary. It keys stages by source key ->
normalized raster; source + `SamplingIdentity` + lattice + background -> fitted lattice; fitted key +
`AdjustmentIdentity` -> adjusted lattice; and a SHA-256 match key over source, sampling,
adjustment and matcher identity -> matched cells. Post-render tint (`PostRenderTint`) is applied to
output colors and never cached or hashed into earlier keys, so a tint-only change performs no decode,
fit, adjustment or matching. An adjustment change reuses the normalized and fitted stages and
re-runs only adjustment and matching; a crop/grid/sampling change refits from the retained
normalized source; a source change decodes again. Every stage reserves bytes against one retained
ceiling, failed or cancelled stages publish nothing, and `StageReport`/`PipelineStats` record which
stages ran. Evidence: `cargo test -p ascii-convert --test artistic_adjustments --test
conversion_pipeline` (11 and 7 tests).

The IMG-001 `ascii-media` decoder applies display orientation once and returns top-down pixels, as described below. `ascii-convert` accepts these top-down raster inputs and never transforms orientation. The decoder rejects unsupported color metadata rather than converting profiles; `ascii-convert` then performs the linear-light normalization described above. A normalized raster is owned linear-premultiplied RGBA, and raster size, stride, input extent, output allocation size, work, and cancellation are checked before and during normalization.

`ascii-convert` sizes column grids from the selected source geometry: custom-crop mode uses the
crop's aspect rather than the full raster, while fixed-pixel surfaces retain floor division and
right/bottom leftovers. The detailed density-conversion result carries any material warning from
normalization (including the sRGB assumption for unknown profile fields) alongside the generated
frame; callers must surface that warning rather than discard it. Optional retained quality patches
are bounded by the shared raster/work budgets before allocation, and their zero-initialization is
charged to work and checked for cancellation at bounded intervals.

Premultiplied RGBA is scanned in a cancellable preflight before normalized output is allocated;
each pixel is charged once for that validation and once for normalization. Straight and opaque
inputs require only the normalization pass.

The normalizer's per-operation raster-byte ceiling covers the checked sum of the borrowed input's
minimum readable extent, `(height - 1) * row_stride + row_bytes`, and its requested owned normalized
pixel storage, `width * height * size_of::<LinearPremultipliedRgba>()`. It includes padding between
rows but excludes trailing bytes after the last pixel. The borrowed input extent is counted exactly
once beside the distinct output, even though the normalizer does not allocate the input buffer.
`Budget` remains an allocation-free per-operation ceiling; it records no shared or process-wide
usage.

`NormalizedRasterResources` is a caller-created, clonable shared owner with a separate ceiling for
concurrently retained normalized output. Normalization reserves the checked output bytes before
allocation, and the returned `NormalizedRaster` holds that RAII reservation until drop; failed
allocation, cancellation, and validation errors release it. The shared owner tracks only the
normalized output it owns, not the borrowed input extent already owned upstream. Density conversion
APIs take the same owner explicitly so callers can share one ceiling across concurrent operations.

Unused input backing capacity and allocator overhead or over-allocation are outside these logical
extent/request checks. The input extent is already included in the per-operation calculation and
must not be subtracted from the `Budget` passed to the normalizer.

## Alpha

`Alpha` is an independent linear value. Straight RGBA input keeps color unassociated until after
transfer decoding, then multiplies linear RGB by alpha. Premultiplied sRGB input is interpreted as
associated in the encoded sRGB domain: for nonzero alpha, unassociate there, decode to linear, and
premultiply in linear light. Premultiplied linear input is already associated in linear light.
Alpha-zero pixels always normalize to transparent black without division, and their hidden channel
bytes are ignored even for premultiplied input. For nonzero alpha, premultiplied channels above
alpha are rejected; nonfinite, out-of-range, and other invalid samples are rejected rather than
clipped.

Ordinary opaque wallpaper must be composited over its chosen opaque `LinearRgb` background in
linear light before matching. `NormalizedRaster::composited_over` provides those colors without an
intermediate allocation. Transparent layers instead use
`LinearPremultipliedRgba::composite_over_layer`, which applies source-over directly to premultiplied
linear RGB and returns the resulting alpha:
`out_rgb = src_rgb + dst_rgb * (1 - src_alpha)` and
`out_alpha = src_alpha + dst_alpha * (1 - src_alpha)`. The result can be composited over another
transparent layer without flattening or re-decoding sRGB; zero-alpha output is canonical transparent
black. Ordinary opaque wallpaper continues to use its existing opaque-background path.

## Palettes

`ConversionSettings::with_color_fit` adds color fitting to the existing density conversion; leaving it unset preserves density-only output. The validated palette modes are original sampled color, an explicit monochrome pair, an ordered fixed palette, canonical xterm ANSI-16/ANSI-256 colors, and a user gradient. `PaletteDistanceSpace::LinearRgb` compares squared Euclidean distance in linear-light RGB. `PaletteDistanceSpace::EncodedSrgb` compares normalized sRGB8 output bytes after quantization. Fixed and ANSI ties select the earliest palette entry.

Gradient stops are finite, lie in `[0, 1]`, are strictly increasing, and must include positions `0` and `1`. Positions are unique, while repeated colors at distinct positions are valid. Gradients interpolate in linear-light RGB. Linear-RGB matching projects onto every segment; encoded-sRGB matching uses bounded global search and returns a result within `1e-6` of the global minimum, retaining the earliest segment for ties within that search tolerance. If bounded work cannot establish the tolerance, resolution fails rather than returning an unchecked approximation. Empty, malformed, nonfinite, unordered, or over-limit definitions return typed errors.

Color fitting compares each glyph using its own mask and resolved colors. For row-major cell samples `C(p)` and byte coverage `M(p) = coverage(p) / 255`, it minimizes mean squared error across pixels and linear RGB channels for `R(p) = B + (F - B)M(p)`. Fixed-background fitting holds the requested background fixed (or resolves it to the selected palette) and solves the foreground. Two-color least squares solves each channel with foreground and background clamped to `[0, 1]`; empty, full, and near-degenerate masks deterministically use the sampled channel mean for both colors. A glyph is selected only after scoring its fitted colors, with stable glyph-index/Unicode tie-breaking.

Palette storage, source sampling, candidate fitting, and frame construction are preflighted against checked operation budgets; cancellation or a failed limit publishes no partial frame. Fixed palettes are capped at 4,096 colors, gradients at 128 stops, and one color-fit patch at 65,536 samples, with lower effective limits where the work budget requires them. A detailed conversion retains the palette kind and cache identity, selected strategy, and—when using ANSI palettes—a notice that names in the xterm table do not determine actual terminal appearance.

CNV-008's `convert_structural` reuses this same fitting implementation for each shortlisted glyph;
it compares candidates using each one's fitted foreground/background pair, rather than fitting one
winner after structural selection. The structural operation preflights aggregate candidate-fit work
along with sampling, shortlist, and reconstruction work.

The color-fit regression pins its synthetic configuration and shared font-fixture source. The
source SHA-256 for `crates/ascii-convert/tests/support/synthetic_font.rs` is
`b77dc05dea837a4abcc03f20d6412290640d22a7885daf8a1783d7da5ab8476b`; the source pin covers
fixture provenance, not generated-font behavior.

The frame stores explicit resolved sRGBA8 foreground and background colors. `ascii-render`'s
`Renderer::write_png` uses those colors and the glyph masks in the normal render passes, not the
source image. It renders one pixel per glyph-mask sample into an owned offscreen sRGB RGBA8
attachment, reads it back in the same submission, and streams top-down scanlines without their GPU
row padding to the pinned `png` 0.18.0 encoder. Density conversion supplies opaque backgrounds;
the exporter rejects non-opaque backgrounds rather than writing premultiplied pixels to PNG.

Construct a dedicated renderer on the caller's device and queue for synchronous exports. It can
reuse its atlas, pipelines, and cells across exports without disturbing a live presenter. Before
allocating the attachment or readback, the exporter checks the grid × glyph dimensions, device
texture/buffer limits, and the operation budget. The raster charge covers the attachment's
logical RGBA8 byte extent, padded mapped readback, codec scratch, and the normal renderer's atlas
and staging footprint. Driver and caller-owned output storage are outside that accounting. Callers
must discard incomplete output on cancellation or error; no storage or path policy is imposed by
the renderer. The opt-in `fitted_density_png_decodes_resolved_foreground_and_background`
offscreen test decodes the production PNG and checks the resolved colors and asymmetric coverage.

The ANSI palette notice remains metadata, not a terminal display guarantee. This PNG path does not
implement ANSI export or desktop integration.

### CNV-005 verification evidence

The main integration of color fitting ran:

```sh
cargo test --locked -p ascii-convert --test color_fit
cargo test --locked -p ascii-render --test glyph_render -- --ignored
```

Result: `color_fit` 27 passed, including the fixed-background, two-color least-squares,
degenerate-mask, palette-mode, gradient dense-reference, and budget/cancellation cases;
the opt-in offscreen `glyph_render` suite 8 passed on a local GPU adapter, including
`fitted_density_png_decodes_resolved_foreground_and_background`. The synthetic color-fit
configuration hash (`c5784309…e4ebed`) and synthetic font fixture hash
(`ed96313c…950f93`) are asserted by `synthetic_color_fit_fixture_configuration_hash_is_stable`.

Environment: Windows 11 build 10.0.26300.10248, x86_64; `rustc 1.100.0 (0ef1bc386 2026-11-09)`,
host `x86_64-pc-windows-msvc`; Cargo `1.100.0 (3acc79c0c 2026-11-05)`.

SHA-256 of the verified sources: `color_fit.rs`
`d701414ba24d2a3f279bd2db12c93adc11f6d06479cffd5b02157aaf5cfbece2`, `palette.rs`
`156abe752bb3b43d97f3fc48f8fc07251044e143605df6ffb98c481de7a42ba0`, `tests/color_fit.rs`
`70b2fad5dae968b81655d5f1b0de75c2c88cf19e06faa02c60dcfdd1fd120b92`, `png_export.rs`
`7075e27a7c35cc5d205d9018f57fa806e2ac107b4e11f1134ff53387b0954bb0`.

## Dithering

Density dithering is optional and defaults to `DitherMode::Off`, which preserves the existing
nearest-mean-coverage choice. Ordered and diffusion modes operate only on normalized linear-light
cell luminance after sampling and background compositing: the scalar target is
`clamp((Y - Y_background) / (Y_foreground - Y_background), 0, 1)`. It is not applied to encoded
bytes, individual RGB channels, retained quality-patch samples, or candidate-specific color-fit
scores; combining a non-off mode with color fitting is rejected.

`Ordered { pattern: Bayer8, seed }` finds the adjacent distinct measured glyph coverages bracketing
the target. It selects the upper level when the target's fractional position within that interval
exceeds `(Bayer_rank + 0.5) / 64`, and otherwise selects the lower level. Targets outside the
measured range select the nearest endpoint; equal coverage levels use glyph-index/Unicode
tie-breaking. Duplicate glyphs do not narrow the interval, and a single-level table selects that
level everywhere. A fixed SplitMix64 finalizer maps the seed to a stable 8x8 phase based on absolute
cell coordinates, never frame number, wall clock, randomness, or thread scheduling.

`ErrorDiffusion { kernel: FloydSteinberg }` processes cells serially in row-major, left-to-right
order. It distributes the residual between adjusted target and chosen measured glyph coverage as
7/16 to the next cell, 3/16 to next-row left, 5/16 to next-row same-column, and 1/16 to next-row
right. Out-of-grid neighbors are discarded; adjusted values clamp to `[0,1]`; ties use the same
glyph rule. This dependency chain is deliberately not parallelized. Two `f64` row buffers are the
only diffusion scratch; their checked bytes join the conversion raster budget. The additional
dither operations, including row-buffer initialization and clearing, are charged to the operation
work budget and capped at 16,000,000 units. Cancellation is polled during scratch initialization,
row clearing, and conversion. Nonfinite residuals, checked-size overflow, allocation failure,
cancellation, or budget exhaustion fail without returning a partial frame.

`DitherMode::cache_identity()` exposes the SHA-256 dither identity before conversion; the detailed
result exposes the same identity. It includes mode, selected kernel or pattern, ordered seed, and
ordered algorithm revision; the coverage-bracketing revision invalidates prior ordered cache keys.
Applications must combine it with source, glyph-table, sampling, color, and conversion settings in
their overall cache key. Dithered density frames retain their configured explicit foreground and
background colors and remain consumable by the existing PNG and ANSI exporters.

### Retained synthetic comparison evidence

The regression test `synthetic_motion_and_scene_change_metrics_match_retained_evidence` compares
each mode against `Off` and asserts the current goldens below. The v1 ordered row is historical,
not the current algorithm. The fixture is a 32×36 image of
8-bit gray byte samples passed through `linear_gray_raster` (linear transfer): a moving horizontal
gradient shifted one source pixel, followed by a 4×3 per-cell checker cut. The cut uses byte samples
96 and 160, interpreted as linear gray and normalized to `96/255` and `160/255` on `[0,1]`; output
cells are 8×12 pixels. Tone MAE is the mean absolute difference between each input cell's linear-gray mean and the selected glyph's measured mean
coverage. Flicker is changed output glyphs between the two gradient frames divided by 12. Glyph
deltas count cell positions different from `Off`; scene-cut carryover is the number of additional
same-scene conversions before the cut frame equals a fresh deterministic conversion (zero here).

| Mode | Gradient tone MAE | Gradient shift changes / flicker | Gradient glyph delta vs Off | Scene-cut tone MAE | Gradient→cut glyph changes | Cut glyph delta vs Off | Carryover frames |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Off | 0.32316176396082397 | 3 / 12 (0.25) | 0 | 0.26862744998698074 | 3 | 0 | 0 |
| Ordered Bayer-8 v1 (obsolete), seed 23 | 0.32406045685406576 | 0 / 12 (0.0) | 1 | 0.26862744998698074 | 2 | 0 | 0 |
| Ordered Bayer-8 v2, seed 23 | 0.32495914974730744 | 0 / 12 (0.0) | 2 | 0.26862744998698074 | 1 | 0 | 0 |
| Floyd–Steinberg | 0.3249591497473075 | 1 / 12 (0.08333333333333333) | 2 | 0.26862744998698074 | 1 | 0 | 0 |

Fixture SHA-256: `73c009fc5946e391fcca501e89a4cfe96aba7bb385eef19422302eb9609aca33`.
Configuration SHA-256: `9192795ae357a250499087e804163084cc222b03e0f17ab8c99369c8159a57c0`.
The current metrics were observed by the coordinator on Windows at successor commit `05a7e7d`;
the new assertions have not themselves been rerun. The v1 row describes the old glyph-count
algorithm. The original CNV-006 PR #353 reported verification on Windows 10.0.26300.9974 x64,
rustc 1.100.0, cargo 1.100.0, using `CARGO_HOME=D:/target/cargo-home CARGO_TARGET_DIR=D:/worktrees/.targets/cnv-006-dither cargo test --locked --package ascii-convert --test density_matcher -- --nocapture`.

These comparisons are specific to their respective algorithms and synthetic inputs; they do not
establish a quality improvement for arbitrary scenes. Zero
carryover reflects frame-independent conversion, not perceptual lag or a temporal quality guarantee.

An additional sequence regression, `moving_sequence_and_cut_compare_with_independent_off_oracle`,
generates seven cell-constant moving-gradient frames at shifts `0,1,2,3,2,1,0`, then three
identical checker-cut frames. It independently computes the undithered nearest-coverage baseline
from the source cell values and measured glyph coverages, and compares that oracle to actual
undithered output. For each mode it reports mean tone error, motion changes over 72 cell
transitions, three-frame glyph reversals over 60 opportunities, differences from the undithered
baseline, cut-transition changes, and cut-frame mismatches against an isolated conversion.
Revisited frames and all three cut frames are checked for deterministic output. These activity and
frame-independence proxies are not perceptual flicker or playback latency measurements.

The generated fixture SHA-256 is
`00a2ab47285238b7bf5ed77cf89389a44ff41972716bcc5dad03ad99417f1ba3` and settings SHA-256 is
`196620745f151380e8f6c451bbc40f62354b060918d5871d0619f66ad8af1e8c`; the test also prints a hash
of the glyph-table fingerprint. At successor commit `05a7e7d`, the coordinator's Windows run
observed ordered-v2 tone MAE `0.18552287553552707`, 4/72 motion changes (Off: 4/72), 0/60
reversals, 8/120 differences from Off, 2 cut-transition changes, and no cut-frame mismatches.
These values are now asserted but the assertions have not been rerun. Run `cargo test --locked
-p ascii-convert --test density_matcher moving_sequence_and_cut_compare_with_independent_off_oracle
-- --nocapture` to collect metrics.

## Filtering and edges

Area/box sampling is the explainable baseline and integrates normalized pixel-square overlap weights over the actual destination-cell footprint in linear light. CNV-003 proposes no alternate reconstruction filter. Any future alternate must be compared using deterministic rights-cleared synthetic thin-line, checkerboard, text, and photo fixtures with grid, font, and crop fixed; publish fixture/configuration hashes and retain the box outputs as the reference. Edge enhancement should be bounded and operate before quantization; strong enhancement can introduce halos. Dithering is optional and can increase flicker in video unless its pattern is temporally stable.

## Input coverage

This build decodes PNG/JPEG, composes 8- and 16-bit APNG, and supports animated GIF through a
bounded low-level decoder path. WebP is recognized only for bounded RIFF and image-header
classification; pixel decoding remains disabled until a codec can meet the decoder budgets.
Extensions are not codec guarantees. Check dimensions and allocation limits before large buffers;
codec limits are one layer of defense, not a substitute for process budgets.

### Image decoder implementation status (IMG-001)

`ascii-media::decode_image` sniffs PNG/JPEG/WebP bytes for still decoding, while
`decode_animation` additionally handles APNG/GIF from the caller's current stream position; neither
opens paths or URLs. The stream is copied into a size-bounded, budgeted snapshot
before codec parsing so all validation and decode passes observe identical bytes. PNG handling
uses `png` 0.18.0 and validates every chunk CRC through an exact terminal IEND. JPEG handling
uses the strict, safe-mode pure-Rust `zune-jpeg` 0.5.5 decoder; it does not cross a native
decoder callback boundary. This build has no linked WebP pixel decoder.

Published PNG/JPEG rasters are top-down and tightly packed as 8-bit RGB or straight-alpha RGBA.
Gray samples expand to RGB; indexed PNG transparency expands to RGBA; 16-bit PNG samples are
rounded to 8 bits. PNG Adam7 and JPEG baseline/progressive are supported. JPEG EXIF display
orientation is applied before enforcing output dimensions. Each `DecodedFrame` carries a
copyable, allocation-free `ColorDescription`: accepted sRGB primaries/transfer interpretation,
actual alpha semantics, compact source-profile provenance, and source range metadata.

`DecodeLimits` carries the core per-operation `Budget`, decoder-local encoded/scratch limits,
dimensions, and a shared `DecodeResources` ledger for concurrent decode slots and retained
memory. The owned input snapshot, codec scratch and temporary rasters are preflighted and
charged before output allocation. PNG scratch includes row/inflater and reader buffers plus the
largest non-IDAT chunk buffer; large IDAT payloads are streamed and are not counted again as
codec scratch. GIF's per-frame palette-index buffer, RGBA compositor canvas, one restore rectangle,
reader buffer, and retained full-canvas frames are preflighted against `max_decoder_bytes`, `Budget`,
and the shared ledger. GIF's `MemoryLimit` is additional per-allocation defense; its application
permit is reserved before parsing. JPEG scan-block work is budgeted with encoded-input work. WebP
is only a linear, allocation-free RIFF chunk scan and is charged as header work; no WebP pixel codec
or decoder scratch is enabled. Retained output remains charged until its `DecodedFrame` is dropped; its
`RasterFrameView` borrows from that owner. Snapshot acquisition requests at most 128 bytes per
caller `Read` and checks cancellation between completed calls; a blocked underlying `Read` cannot
be interrupted. Codec compressed-input reads use a 128-byte buffer; JPEG marker/entropy FF-fill
loops poll at 8 KiB offsets. WebP container scans poll between chunk headers. GIF input reads poll
between refill calls. Pixel normalization polls at each row boundary and after each 128 pixels within a row.
WebP classification ignores reserved VP8X and ANMF bits, and rejects canvases exceeding the
format's pixel-count limit, animation frames outside the canvas, and frame dimensions
inconsistent with their nested image headers. These checks do not validate compressed pixels
or establish a safe WebP decoder.
These checks bound work intervals but
are not CPU or I/O preemption: codec work may continue until its next poll, and a caller's
in-progress `Read` cannot be interrupted until that call returns. Malformed input, cancellation,
and failed budget checks release reservations without publishing partial frames.
Codec-provided allocation limits remain defense in depth; application accounting is not an
allocator-enforced process memory limit.

Rights-cleared generated fixtures exercise PNG color/depth/interlace variants and JPEG baseline
and progressive scans. The 3x2 WebP fixtures use Pillow 12.2.0/libwebp 1.6.0, lossy quality 75
method 6 and lossless quality 100 method 6, with exact alpha for lossy RGBA. Their generation
settings (SHA-256 `5a96886b8f939d20359a0cf06da1b79385170b048c1274427839ff029d4c9999`) and
per-fixture hashes are recorded in `image_capabilities.rs`. They cover rejection of still lossy
RGB/RGBA and lossless RGB/RGBA, and classification of two-frame WebP (`100ms`, loop count 0).
The generated APNG and malformed WebP cases must not publish a still frame. The cancellation
case releases the WebP snapshot and slot, then reuses the same ledger to decode a still PNG.
None of these fixtures is evidence of WebP pixel decoding or WebP animation composition.

Short-input recovery tests derive a PNG from the rights-cleared 1x1 RGB fixture generated by the
pinned `image` PNG encoder (samples `10,20,30`; the compressed raster and remaining IDAT framing
are omitted after its zlib header), and a JPEG from the rights-cleared 4x3 baseline fixture
documented in `image_decode_jpeg_controls.rs` (SHA-256
`90f84b4bf806830d877894c41bc6ab5b0688565237094060abeca4b2fdee4982`; its EOI marker is omitted).
Each test reports source and derived-input SHA-256 values under the existing fixture-hash policy,
asserts malformed-input errors release active-decode and CPU-byte reservations to their baseline,
then decodes the complete source fixture successfully using the same resource ledger.

These fixture checks do not imply native-codec, performance, or platform-support claims.

The bounded admission mutation harness in `ascii-media/tests/media_admission.rs` mutates
rights-cleared generated PNG, JPEG, one-frame APNG, and GIF fixtures with 12 mutations per fixture
(48 total), using four fixed per-format seeds and fixed xorshift32 selection. For each format, one
first-byte header mutation must return `Unsupported(UnsupportedFormat)`; the other 11 single-byte
mutations include a final-byte bit flip and seeded mutations. Free-form mutation results may be
successful decodes, but failures are restricted to typed malformed, unsupported, or budget errors.
After every mutation the test checks shared-ledger usage returns to baseline and decodes the original
fixture again with that ledger. A separate zero-raster-budget case checks a typed budget rejection,
ledger reclamation, and subsequent valid PNG decode. This is bounded deterministic test coverage.

The short-stream regression uses the same synthetic fixtures with one-byte reads and one
interrupted read per stream. It injects an early EOF after format sniffing, requires a typed
malformed error, and retries each complete format while previously decoded still and animation
outputs remain alive. Their pixels and ledger charges must survive failed and successful decodes,
and the charges must be released when the outputs are dropped. This test does not establish
coverage for blocking readers or an external consumer's admission policy.

The isolated admission helper also contains a channel-ordered cross-format scenario: it retains
PNG and GIF output, holds admitted APNG and JPEG snapshots, rejects another GIF at the shared
decode-slot limit, cancels APNG, and rejects a CRC-corrupted PNG while JPEG remains admitted.
It checks live output pixels and exact ledger charges through each transition, then retries all
four original corpus inputs and checks that each output releases its reservation. Its 5-second
channel timeouts and 30-second helper timeout are deadlock guards, not performance claims.
This scenario requires execution on the current head before it constitutes test evidence.

The isolated `fuzz/` cargo-fuzz workspace seeds `image_decode` with valid small PNG, JPEG, APNG, and
GIF files while retaining malformed PNG/JPEG/GIF signature and truncated-GIF inputs. Source values
are the repository-owned `png()`, `jpeg()`, `apng()`, and `gif()` fixtures in
`ascii-media/tests/media_admission.rs`: PNG RGB `[10,20,30]`; JPEG RGB
`[255,0,0,0,255,0]`; APNG RGBA `[10,20,30,255]`; and GIF's black/red palette with index `1`.
The PNG and APNG files are minimal hand-encoded PNG chunks with stored-DEFLATE scanlines matching
those samples; APNG has one `acTL`/`fcTL` frame, delay 1/10, source blend, and no disposal. The GIF
is a GIF89a one-pixel image with the fixture's two-color global palette and LZW codes clear/1/end.
The JPEG seed was emitted from the fixture's two RGB pixels by Windows System.Drawing at quality
100 (baseline JFIF). These synthetic pixels are repository-authored; no third-party or remote media
is included. The checked-in files are the canonical bytes; SHA-256 (file name: digest):

* `repo-png-1x1`: `933e837b65f7007d4ed27364ba24037b769d46cdb80e79fdf7e642a36a7f3278`
* `repo-jpeg-2x1`: `e61856a6e51f8987cab333fd4ccb1576eb314a22abeb50bb5a22fba4ce34041f`
* `repo-apng-1x1`: `05a878c75d857d40ed5d50fef085c233337f2f531526f179dc0a9dd1b1741ed5`
* `repo-gif-1x1`: `b3f33710ac622e7e8ba3c414ee4d9329ef9a233d2f705811484924add38ff253`
* `jpeg-markers`: `32461d5bd1773012acef0ba15636752949bd7c2ce50f9172159d9f56cf0dd9af`
* `png-signature`: `4c4b6a3be1314ab86138bef4314dde022e600960d8689a2c8f8631802d20dab6`
* `tiny-gif`: `3b7b8a4b411ddf8db9bacc2f3aabf406f8e4c0c087829b336ca331c40adfdff1`
* `truncated-gif`: `610f5ae4d76e332636a17bd357fd6ce99029316a99d320280d4d77a746bf29e8`

The build configuration specifies Rust `1.100.0` in `rust-toolchain.toml`; `ascii-media` pins
`image` 0.25.10 with only PNG/JPEG features, `png` 0.18.0, `gif` 0.14.0 with `std`, and
`zune-jpeg` 0.5.5 with `std`. `Cargo.lock` and `fuzz/Cargo.lock` record the corresponding dependency
graphs; the fuzz workspace pins `libfuzzer-sys` 0.4.10. These are repository configuration facts,
not a claim about the toolchain or features used in any unrecorded execution.

The corpus also retains hostile, allocation-heavy and malformed seeds: 2^31-1 PNG dimensions, a
~3 KiB deflate stream that expands to 1 MiB, a PNG cut inside IDAT, a JPEG SOF of 65535 x 65535,
a GIF with a 65535 x 65535 logical screen, 300 tiny GIF frames, an APNG declaring 16,777,215
frames, an APNG sub-frame outside its canvas, and WebP containers (animated 2^24 canvas plus the
four pinned still-WebP fixtures from `image_capabilities.rs`). `fuzz/corpus/image_decode/MANIFEST.json`
records each seed's SHA-256, size, format, provenance, the exact outcome category of `decode_image`
and `decode_animation` under the libFuzzer harness limits, and the build identity (dependency
versions read from `Cargo.lock`, enabled decoder features, WebP pixel decode disabled, FFmpeg not
built). `ascii-media/tests/corpus_manifest.rs` regenerates the generated seeds byte-for-byte and
fails if any file, digest, outcome or build version drifts; a directory/manifest cross-check
rejects unlisted files. It also runs a bounded in-process mutation pass (160 bit-flip, boundary
overwrite, truncation and 0xFF-run mutations per seed through both entry points, 60 s harness
limit) that requires typed failures, no WebP success, in-limit outputs and ledger reservations
back at baseline after every case. Regenerate with
`ASCIIWALL_REGENERATE_CORPUS=1 cargo test -p ascii-media --test corpus_manifest`.
Long libFuzzer runs need a nightly toolchain new enough for the workspace's Rust 1.100 floor; the
nightly installed on the Windows development host is older, so no new long-run fuzz result is
claimed here. The in-process pass and the historical run above are the evidence on record.

`image_decode.rs` and `animation_decode.rs` assert the valid still/animation seeds decode through
their intended APIs and release ledger reservations. On the original IMG-004 branch, one Windows
ASan libFuzzer run completed 234,046 executions over eight seeds without a crash; that historical
run does not verify this integration or establish a current-head fuzz pass.

### Image capability contract (IMG-002)

`ascii-media::image_capabilities()` reports still PNG, baseline/progressive JPEG, APNG composition,
and animated GIF composition. APNG supports 8- and 16-bit samples, participating or separate
default images, and Adam7 subframes. A separate default is validated but never seeds the animation
canvas. OVER blends straight sRGB colors in linear light with linear alpha, then re-encodes and
rounds to the canvas sample depth; 16-bit composition and disposal history retain precision before
final 8-bit output rounding. GIF remains animation-only. For recognized still WebP, the decoder
reports `Unsupported(StillWebp)` and recommends PNG or JPEG instead of treating it as an unknown
format. APNG and animated WebP are not decoded as static images; their animation markers can
produce `Unsupported(AnimatedImage)`. WebP classification checks RIFF extents, chunk bounds and
padding, alpha placement, and fixed VP8/VP8L headers. Extended still images must have matching
VP8X canvas and image-header dimensions; this does not validate compressed pixels.

There is no media-worker executable, authenticated job protocol, process supervisor, or Windows
confinement setup in this branch. `ascii-media` is a library decoder: its shared
`DecodeResources` ledger bounds active decode slots and accounted input/scratch/output bytes only
among callers that share that in-process ledger. It cannot bound allocations made by a hostile
codec outside the ledger, reclaim a decoder stuck in native/codec work, or enforce an aggregate
per-process limit across independent callers. A Windows Job Object would add process and resource
limits, but alone would not restrict inherited handles, filesystem access, or network access.

The concrete blocker to still-WebP support is that the available `image-webp` 0.2.4 lossless
decoder has an upstream VP8L Huffman-group allocation path whose size is not proven by the
declared canvas dimensions. That violates the byte-accounting contract; placing it in a worker
with a Job Object could contain total memory but does not establish the required authenticated
input-only/no-secondary-I/O boundary or an acceptable decoder scratch envelope. The crate also
does not provide the missing still-codec worker, process lifecycle, IPC authentication, or safe
Windows launch/confinement implementation. Therefore all still WebP flags remain false; this
branch does not claim that a worker sandbox or complete still VP8/VP8L/alpha support exists.

To unblock enablement, an implementation must add and test the worker/supervisor boundary:
one-use authenticated jobs carrying bounded encoded snapshots rather than paths/URLs; explicit
handle inheritance and denial of unrelated filesystem/network access; aggregate memory and CPU
limits; cancellation that terminates and reaps the child; and bounded, auditable decoder
allocations for VP8, VP8L, and alpha. It must also prove malformed-input failure releases the job
and returns no partial frame, and verify color/orientation semantics. Until then the existing
`image_capabilities.rs` lossy RGB/RGBA, lossless RGB/RGBA, animated, and malformed WebP fixtures
are rejection/classification tests only—not decode-support evidence.

`Cargo.lock` has no WebP pixel codec. The previously pinned `image-webp` 0.2.4 derives the VP8L
Huffman group count from the maximum untrusted 16-bit meta-code rather than the number of
canvas tiles: one tile can select a count of 65,536 groups. Compressed lossy alpha also invokes
that VP8L decoder. The VP8 path allocates declared token partition sizes before confirming that
the bytes exist within the chunk. `set_memory_limit` does not constrain those allocations, and
the library has no operation work counter or cancellation hook inside buffered decoding. This
build does not rely on its memory limit or a canvas-only estimate to enable any WebP variant.

The current build matrix is: PNG still and JPEG baseline/progressive decode; APNG and animated
GIF compose; WebP lossy, lossless, lossy-alpha and lossless-alpha stills are classified but not
decoded; WebP animation is classified but neither routed nor composed. No WebP capability flag
is enabled. The separate VID-001 video branch uses a Windows-only isolated FFmpeg worker for
VP8/VP9 in IVF, not a WebP decoder in this build. Its process memory cap alone would not establish
WebP work limits, pixel/color semantics, animation rejection, or the worker's attack surface.
Reusing it requires a reviewed WebP-specific worker protocol, codec build and configuration,
bounded work/cancellation, shared-ledger accounting, and exact-build pixel fixtures before any
variant can be enabled.

JPEG display orientation is applied once while producing the normalized top-down raster. The
returned `RasterFrameView` carries `RasterOrientation::TopDown`; consumers must use that pixel
orientation and must not apply source EXIF orientation again. When Orientation is absent, identity
is used; malformed Orientation tags and malformed ExifIFD pointers return
`Malformed(InvalidEncodedData)` rather than being silently ignored or treated as absent. The eight
generated asymmetric orientation fixtures and expected output hashes are maintained in
`image_decode_jpeg_controls.rs`.

The repository currently has no CLI doctor or import-error surface to consume the capability
report. Those user-facing diagnostics remain blocked until those product surfaces exist; callers
can query the media-library API in the meantime.

For accepted PNG, JPEG, APNG, and GIF, `ColorDescription::source_profile()` distinguishes observed
sRGB metadata from untagged data handled under the documented sRGB assumption. PNG/APNG and GIF
samples use the full range; JPEG source range is unspecified because the decoder has no authoritative
range tag. APNG and GIF output is straight-alpha RGBA; PNG orientation is applied once to the
complete APNG canvas after frame composition. Untagged values are not claimed to have undergone
profile conversion. Embedded ICC, uncalibrated/unknown EXIF color space, non-sRGB PNG `gAMA`/`cHRM`,
and unsupported transfer/HDR metadata fail with typed color-description errors; no ICC or HDR
conversion accuracy is claimed.
Duplicate EXIF ColorSpace tags are malformed, even when their values agree, so conflicting
descriptions cannot be silently labeled sRGB.

`ascii-media::decode_animation` shares a normalized APNG/GIF timeline with deterministic
`Animation::frame_at` selection. It applies a 10 ms minimum delay, bounds each loop to 24 hours and
256 frames, and accounts canvas, restore history, decoder scratch, and retained output against
`DecodeLimits`/`DecodeResources`. APNG supports 8- and 16-bit source/over blends with either
participating or separate default images and none/background/previous disposal. GIF supports palette
transparency and keep/any, background-color, and previous disposal with finite/infinite play
semantics. GIF still images, animated WebP, and all WebP pixel decoding remain unsupported; GIF ICC,
XMP, and user-input-dependent variants return typed errors. No CLI doctor/import-error surface or
application preview/export consumer exists yet, so those acceptance criteria remain open.
