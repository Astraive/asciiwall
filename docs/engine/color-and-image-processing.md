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

Decode within limits and apply display orientation once in the decoder; then interpret source color metadata, decide alpha compositing background, select crop/contain/cover, resample, and apply artistic adjustments such as exposure, contrast, gamma, saturation, and edge emphasis. Distinguish physical color conversion from user-selected artistic distortion.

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

Support original per-cell color, monochrome foreground/background, fixed palettes, ANSI-16, ANSI-256, and user gradients. Palette matching space is a configurable algorithm choice; do not confuse a named terminal palette with the actual colors a user's terminal may display. PNG export uses explicit colors, while ANSI export is subject to terminal interpretation.

Background/foreground separation can be a single fixed background for speed or a two-color cell fit for quality. The latter must evaluate the character mask and color solution together; selecting a glyph only by average brightness then changing both colors can undermine its meaning.

## Filtering and edges

Area/box sampling is a practical baseline for shrink-heavy conversion. Compare alternatives with thin lines, checkerboards, text, and photographs. Edge enhancement should be bounded and operate before quantization; strong enhancement can introduce halos. Dithering is optional and can increase flicker in video unless its pattern is temporally stable.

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
