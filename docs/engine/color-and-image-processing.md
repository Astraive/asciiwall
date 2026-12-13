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

This standalone operation requires callers to supply fitted samples. The current density-conversion
entrypoints do not invoke it, so they do not yet provide an adjusted fit-to-glyph pipeline.

There is no application cache/decode owner or tint/render boundary in this workspace API.
Consequently this module can specify that adjustment changes occur after reusable normalized
source/fitting, but cannot wire cached-source reuse or prove that post-render tint bypasses both
decode and glyph conversion. Those integration acceptance checks remain open until an owning cache
and renderer API exists; no cache façade is fabricated here.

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

## Filtering and edges

Area/box sampling is the explainable baseline and integrates normalized pixel-square overlap weights over the actual destination-cell footprint in linear light. CNV-003 proposes no alternate reconstruction filter. Any future alternate must be compared using deterministic rights-cleared synthetic thin-line, checkerboard, text, and photo fixtures with grid, font, and crop fixed; publish fixture/configuration hashes and retain the box outputs as the reference. Edge enhancement should be bounded and operate before quantization; strong enhancement can introduce halos. Dithering is optional and can increase flicker in video unless its pattern is temporally stable.

## Input coverage

Start with PNG/JPEG and add WebP, GIF, APNG, and other formats only when the actual codec feature set and animation semantics are tested. Extensions are not codec guarantees. Check dimensions and allocation limits before large buffers; the image crate's limits are one layer of defense, not a substitute for process budgets. [S27](../research/source-register.md#s27) [S28](../research/source-register.md#s28)

### Image decoder implementation status (IMG-001)

`ascii-media::decode_image` sniffs PNG/JPEG bytes from the caller's current stream position; it
does not open paths or URLs. The stream is copied into a size-bounded, budgeted snapshot before
codec parsing so all validation and decode passes observe identical bytes. PNG handling uses
`png` 0.18.0 and validates every chunk CRC through an exact terminal IEND. JPEG handling uses
the strict, safe-mode pure-Rust `zune-jpeg` 0.5.5 decoder; it does not cross a native decoder
callback boundary. The `image` 0.25.10 dependency is used for orientation metadata and test
helpers, not as the PNG/JPEG decode backend.

Published rasters are top-down and tightly packed as 8-bit RGB or straight-alpha RGBA. Gray
samples expand to RGB; indexed PNG transparency expands to RGBA; 16-bit PNG samples are rounded
to 8 bits. PNG Adam7 and JPEG baseline/progressive inputs are supported. JPEG EXIF orientation
is applied before enforcing output dimensions. Untagged content is assumed sRGB; embedded ICC
profiles, APNG, unsupported JPEG color models/depths, and non-sRGB PNG `gAMA`/`cHRM` color
descriptions are rejected as explicit capability errors rather than silently mislabeled.

`DecodeLimits` carries the core per-operation `Budget`, decoder-local encoded/scratch limits,
dimensions, and a shared `DecodeResources` ledger for concurrent decode slots and retained
memory. The owned input snapshot, codec scratch and temporary rasters are preflighted and
charged before output allocation. PNG scratch includes row/inflater and reader buffers plus the
largest non-IDAT chunk buffer; large IDAT payloads are streamed and are not counted again as
codec scratch. Progressive JPEG scan-block work is budgeted separately from pixel work. Retained
output remains charged until its `DecodedFrame` is dropped; its `RasterFrameView` borrows from
that owner. Snapshot acquisition requests at most 128 bytes per caller `Read` and checks the
token between completed calls; cancellation cannot interrupt an underlying `Read` while it is
blocked. Codec compressed-input reads use a 128-byte buffer, and JPEG marker/entropy FF-fill
loops poll at 8 KiB offsets. Pixel normalization polls at each row boundary and after each
128 pixels within a row. These checks bound work intervals but are not CPU or I/O preemption:
codec work may continue until its next poll, and a caller's in-progress `Read` cannot be
interrupted until that call returns. Deterministic tests cover regular/Adam7 PNG, progressive JPEG
refills, cancellation inside both JPEG FF-fill loops, and cancellation partway through a one-row
grayscale PNG normalization pass.
Malformed input, cancellation, and failed budget checks release reservations without publishing
partial frames. Codec-provided allocation limits remain defense in depth; application
accounting is not an allocator-enforced process memory limit.

Rights-cleared generated fixtures exercise PNG color/depth/interlace variants, JPEG baseline
and progressive scans, malformed/truncated inputs, metadata policy, and budget/cancellation
paths. Their generated configuration and SHA-256 values are printed/asserted by the focused
tests. These fixture checks do not imply native-codec, performance, or platform-support claims.
