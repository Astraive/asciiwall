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

Let the source aspect ratio be `W/H` and the measured character-cell aspect be `cw/ch`. For a chosen column count `C`, select `R = round-half-up(C * H/W * cw/ch)` rows using exact integer arithmetic; reject a zero-row result. For a fixed pixel surface, floor width and height by the measured cell dimensions; unused right/bottom pixels stay outside the output grid. A 1920x1080 source, 240 columns and 8x16 cells produce exactly 68 rows.

Measure actual glyph advance and line height; do not assume characters are square. Font changes can alter grid geometry and invalidate descriptor/cache data. Crop and fit transformations used by conversion must be the same transforms used for pointer mapping and previews.

## Analysis stages

The decoder applies display orientation once, then color normalization interprets transfer and alpha and produces top-down linear-premultiplied pixels. Fit/crop and sampling operate on those pixels before artistic exposure, contrast, gamma, saturation, or edge adjustments. Box sampling integrates pixel-square overlap weights across each inverse-mapped destination-cell or subcell footprint in linear light; sampling composites source pixels and contain letterboxes over the configured background. Nearest sampling chooses the pixel containing each inverse-mapped sample center with floor boundaries, assigning an exact source right/bottom edge to the last pixel. Quality modes may retain bounded subcell luminance patches and derivative descriptors; patch dimensions belong in sampling/cache identity.

A fast mode uses calibrated glyph coverage. A quality mode shortlists masks by coverage and edge orientation, then minimizes bounded reconstruction error. A contour mode emphasizes structure and intentionally discards low-contrast texture; it must not be sold as universally more faithful.

## Shared fit, crop, and cache geometry

Resolve the output grid before fitting. Column sizing uses exact integer round-half-up with the measured cell aspect; fixed pixel surfaces floor each dimension by its cell size, so unused right/bottom pixels are outside both the output grid and its display transform.

`FitTransform` uses pixel-edge coordinates and is the single source/display mapping used by sampling and returned with the conversion. Preview and pointer mapping consume that same transform rather than estimating a second crop. Contain uniformly scales the complete source into a centered display rectangle; uncovered letterbox pixels contribute the configured background. Cover uniformly scales a centered source crop to fill the display. `CustomCrop` maps its normalized source rectangle to the full display rectangle and may scale each axis differently. The point-mapping methods accept rectangle boundaries but return no mapping for contain letterboxes, non-finite points, or source points outside the crop. Area integration treats crop right/bottom edges as exclusive and clips every pixel-square overlap to the crop, avoiding reads outside the raster.

An optional quality patch retains row-major linear-luminance samples per output cell and mean absolute horizontal/vertical finite-difference descriptors. Each dimension is validated in `1..=64` (at most 4096 samples per cell). Whole-job raster-byte accounting includes normalized pixels and retained patch/descriptor storage; work accounting includes patch sampling, descriptor computation, and one initialization unit per retained luminance value. These bounds are preflighted before raster normalization or patch allocation. The sampling identity includes resolved source/display geometry, source and output dimensions, grid/cell geometry, fit mode, filter, and optional patch dimensions; row stride does not change sampling identity.

Box overlap weights normalize each axis before multiplication, so valid tiny footprints remain sampleable even when their absolute area product underflows.

The focused regression command is `cargo test -p ascii-convert --test sampling_geometry -- --nocapture`. Its fixed-filter case compares box against nearest on code-defined 4×6 Gray8 thin-line, checkerboard, text-like, and synthetic photo-like ramp fixtures. It keeps the measured synthetic font (`synthetic_font(false)`, glyphs `BA `, 8 px raster, 8×12 cells, baseline 9), one 8×12 output cell, contain fit, 1×1 patch, linear opaque top-down input, and black/white linear foreground/background fixed. No external fixture or network input is used. The test prints a SHA-256 fingerprint covering the fixture bytes, expected samples, generated font bytes, configured dependency versions and feature set, and comparison settings; retain that value with the actual Rust toolchain and host target when recording test evidence. Box remains the explainable baseline; these comparisons do not claim that nearest is generally higher quality.

## Parallelism

Independent cell descriptors and candidate evaluation can be split across rows/tiles using a bounded pool. Error-diffusion dithering introduces order dependencies; do not parallelize it as though each pixel/cell were independent. Ordered dithering is a simpler deterministic parallel alternative.

The density path checks cancellation every 32 output cells, every 64 glyph candidates, and every 256 sampling/patch operations; it also checks while zero-initializing retained patch storage, at most 256 values apart. Results carry the caller's original generation, frame and timing identity so stale conversions can be discarded after settings change.

## Numerical behavior

Density matching clamps normalized coverage to `[0, 1]` for either foreground/background polarity and resolves equal-distance glyphs by font glyph index, Unicode scalar, then stable table order. Reject empty/overflowing geometry and indistinguishable foreground/background luminance; check cancellation at bounded work intervals. Box sampling normalizes overlap by footprint width and height before combining weights, avoiding absolute-area underflow for tiny valid crops. The initial implementation can use floating-point computation with tolerance-based GPU comparison; do not promise bit-identical output across all hardware.

## Required tests

A uniform patch produces the expected coverage order for both light-on-dark and dark-on-light styles. A circle stays circular under cell-aspect correction. Thin horizontal/vertical/diagonal lines favor appropriate masks in structural mode. Transparent edges do not produce dark halos. Hard scene cuts reset temporal history. Changing only a post-render tint must not trigger image decoding.

Structure-aware ASCII has published prior art; these stages are the project's proposed practical algorithm, not a claim to reproduce a particular paper exactly. [S39](../research/source-register.md#s39)
