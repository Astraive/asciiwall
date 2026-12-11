# ASCII quality evaluation and algorithm tradeoffs

## Quality is not one score

A useful ASCII rendering preserves recognizable structure at a chosen character budget while remaining visually coherent in motion. Pixel error alone can prefer dense glyphs that hide edges; edge emphasis alone can destroy tonal regions. Existing structure-based ASCII research is prior art, not proof that a simple cell matcher reproduces that work. [S39](../research/source-register.md#s39)

Evaluate tone fidelity, edge/orientation fidelity, silhouette recognizability, palette fidelity, glyph readability, temporal stability, and cost separately. Keep the original image, grid size, font metrics, crop, and palette fixed when comparing matchers.

## Calibration corpus

Use synthetic ramps, checkerboards, thin diagonals, vertical/horizontal edges, circles, text-like detail, solid fields, and alpha boundaries; then rights-cleared photographs with faces, foliage, buildings, night scenes, and low contrast. Include portrait/wide crops. For video include slow pan, fast motion, hard cut, fade, camera noise, and compression artifacts.

Do not select only examples that make one algorithm look good. Keep fixtures and settings hashes with every comparison. Human preference tests should present matched conditions and randomize ordering where practical.

## Proposed metrics

Reconstruct glyph masks into a comparable luminance raster and measure normalized tone error. Compare edge maps/orientation histograms at the cell scale. Measure changed-glyph fraction between adjacent frames after accounting for source motion where feasible. Track temporal lag after a scene cut. Report these alongside throughput and memory.

These metrics are engineering diagnostics, not a universal perceptual truth. A highly stable output can simply be frozen, so temporal scores must be paired with responsiveness and fidelity. A smaller grid doing less work is not an equal-quality performance win unless the reduction is explicit.

## Matcher tuning

Density mode is the fast baseline. Structural mode uses calibrated glyph masks, a cheap descriptor shortlist, and bounded detailed reranking. Tune tone/shape/edge weights with a reproducible corpus rather than hard-coding one ramp that only looks good in one font.

Temporal hysteresis is a caller-driven, portable post-matcher stage. It stores glyph IDs and accepts media timestamps, semantic source/glyph/settings fingerprints, and a generation from its caller; it never reads a wall clock or native/UI state. An explicit cut, seek, source, font/grid, or decode reset discards history even if that frame fails. With valid grid dimensions, changed fingerprints or geometry, backward or duplicate timestamps, and gaps beyond the configured maximum discard history even if cancellation, a bad payload, or an insufficient budget prevents that frame from publishing. The next successful frame starts fresh. Reusable gaps are bounded to 30 seconds. `TemporalScratch::invalidate` advances a monotonic generation barrier; repeated or older invalidations have no effect, and frames from other generations are rejected before they can reset history. Callers still own asynchronous publication and reservation tracking.

For each cell the matcher supplies the independent winner's score, the old glyph's score in the current frame, and local motion in `[0, 1]`. Retention requires a positive `maximum_threshold × weight × min(elapsed_media_time / 1 s, 1) × (1 − motion)` and an improvement strictly below it. Zero weight, zero threshold, full motion, and unknown motion (supplied as `1.0`) select the independent winner, including ties. The portable module caps grids at one million cells and preflights two `u32` glyph IDs per cell against the raster budget. It releases incompatible larger buffers on a grid resize, checks cancellation during processing and before publication, and does not publish or retain a newly allocated staging buffer on failure.

Temporal comparisons should report changed-glyph fraction with motion context, reconstruction error, and scene-cut lag together. Low churn alone is not a quality win: a frozen image must fail responsiveness and reconstruction checks. Record fixture and configuration hashes, platform/toolchain, and the exact commands with each measurement; do not infer a universal quality or throughput guarantee from synthetic fixtures.

### CNV-010 deterministic synthetic evidence

The checked-in two-cell synthetic sequence reports changed-glyph fraction `0/2 = 0.0` for static score noise (the retained candidates' supplied reconstruction-score proxy averages `0.20`, versus the independent winner's `0.10`), `2/2 = 1.0` for a high-motion pan (selected score proxy `0.05`), and `2/2 = 1.0` on the hard-cut frame (cut lag `0` frames). These are deterministic API-contract fixtures, not image-quality measurements or broad performance claims.

Historical evidence at `27877b36023294a41897af30c677785d62c56a06`: fixture SHA-256 `3ff1cbd12edf47ee7fd86717ff2657b0e1ea8a745f1ec84013aa435205a40a61` (`crates/ascii-convert/tests/temporal.rs`); canonical sequence/config SHA-256 `aefe75d5d9848245b0b1427bc45d96b98a2041f68f81af669fa1475c74897ff7` over `weight=1.0;maximum_threshold=0.2;maximum_history_gap_ns=2000000000;grid=2x1;timestamps_ns=0,1000000000,1100000000,1200000000;static=(best=0.1,prior=0.2,motion=0.0);pan=(best=0.05,prior=0.3,motion=0.9);cut=hard-cut`. Environment: Windows 10.0.26300.9974 x64, Rust `1.100.0 (0ef1bc386 2026-11-09)`, Cargo `1.100.0 (3acc79c0c 2026-11-05)`, Python `3.12.10`.

Commands and observed results (each Rust command ran with `CARGO_HOME=D:/worktrees/cnv-008-cargo-home-isolated CARGO_TARGET_DIR=D:/worktrees/cnv-010-temporal-target`): `cargo test --offline --locked -p ascii-convert --test temporal` (7 passed); `cargo test --offline --locked -p ascii-convert --test structural_matcher --test density_matcher` (41 passed); `cargo clippy --offline --locked --workspace --all-targets -- -D warnings` (passed); `cargo fmt --all -- --check` (passed); `python scripts/check-repository.py` (passed).

Boundary fixture SHA-256 `bc31a85e0318b21893cd861c00d1ba421d04f0f18f6563f8031694cc88fe6a04` (`crates/ascii-convert/tests/temporal_boundaries.rs`); motion sequence/config SHA-256 `8ab06cd16c8237a847b1c5865359f4af69122b48f0e20cccdb95c2c7eb8b6e14` over `weight=1;maximum_threshold=0.25;maximum_history_gap_ns=2000000000;grid=4x1;initial=1;winner=2;best_score=0.25;elapsed_ns=250000000,500000000,1000000000;improvement=0.125,0.125,0.125,0;motion=0,0.5,0.75,1`. The fixtures are generated in-process with no external inputs. Run `cargo test --offline --locked -p ascii-convert --test temporal --test temporal_boundaries` for the public contract and `cargo test --offline --locked -p ascii-convert --lib temporal::tests` for cancellation during staging; the historical results above do not cover these boundary regressions.

The separate sibling-stack regressions were run without merging those branches into CNV-010: at `feat/cnv-009-contour` head `a6e207b9c0273187c1c161502cac6f50de55a637`, `CARGO_HOME=D:/worktrees/cnv-008-cargo-home-isolated CARGO_TARGET_DIR=D:/worktrees/cnv-009-contour-target cargo test --offline --locked -p ascii-convert --test contour_matcher` (3 passed); at `feat/cnv-011-bounded-workers` head `e97c1bf1a62e98ff9f3ff5bbc347aa5f86385cde`, `CARGO_HOME=D:/worktrees/cnv-008-cargo-home-isolated CARGO_TARGET_DIR=D:/worktrees/cnv-011-target cargo test --offline --locked -p ascii-convert --test conversion_worker` (2 passed). These are test evidence only; CNV-010 remains directly based on CNV-008, and its sole hard issue dependency is #219.

## Color and font effects

Dark-on-light versus light-on-dark needs deliberate calibration; inversion is not always just reversing a hand-written string. Glyph coverage depends on actual font, size, antialiasing, and cell geometry. [S26](../research/source-register.md#s26) Foreground/background colors and alpha influence perceived density, so document whether matching uses luminance-only or a color-aware reconstruction objective.

## Acceptance

The density baseline must be stable and explainable. Structural mode should show a demonstrable quality improvement on a balanced set at its stated cost. Offer both rather than forcing the most expensive algorithm. Publish representative comparisons with licenses and measured conditions, not fabricated screenshots or cherry-picked FPS claims.
