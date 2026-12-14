# Glyph matching, fonts, and character sets

## Glyph table

Build an immutable glyph table from a font fingerprint, raster size, cell dimensions, baseline, glyph repertoire, and rendering mode. Rasterize masks with the chosen font library, then store coverage, bounding box, centroid, edge-orientation features, and the mask itself. Rasterization support is not equivalent to text shaping support. [S26](../research/source-register.md#s26)

### Executable font-table contract

`GlyphRepertoire::from_preset(GlyphRepertoirePreset::{PrintableAscii, BlockElements, BraillePatterns, AllSupported})` creates named printable ASCII (U+0020–U+007E, including space), Unicode blocks (U+2580–U+259F), Braille (U+2800–U+28FF), or the combined set. `GlyphRepertoire::new(&str)` accepts validated subsets, sorts them canonically, and reports deterministic duplicate/unsupported failures as `Error::Glyph { character, reason }`. The public `is_supported_single_cell_scalar` predicate is the shared scalar contract; `build_glyph_table` accepts only `&GlyphRepertoire`, so raw strings cannot bypass validation.

Font lookup is direct and substitution is disabled. A missing cmap entry returns scalar-specific `GlyphUnavailable`; an advance wider than `cell_width` returns `MultiCellMetrics`. `GlyphMetrics::cell_classification(cell_width)` exposes the retained record's measured single-cell/multi-cell classification. `measure_cell_width(font, repertoire, raster_size, budget, cancellation)` returns the ceiling of the widest measured advance through the same parser path, so hosts derive the default cell width from the selected font (the `asciiwall` and `asciiwall-desktop` defaults are 16 px raster, measured width, 16 px height, baseline 13) instead of hard-coding a width that real monospace fonts exceed.

`build_glyph_preview` rasterizes one supported scalar through the same glyph-table path and returns row-major 8-bit coverage plus its mean. Its state is `Available`, `Unavailable`, `Invisible`, or `MultiCell`; space remains `Available` with its real blank mask, and unavailable/multi-cell glyphs have no mask. No fallback/tofu mask is synthesized.

The bounded `ascii-media::parse_ascii_clip` reader validates complete uncompressed v1 clips, including glyph entries through the shared strict-scalar predicate, frame index, payload ranges, CRC-32, glyph references, and decoded-memory bounds. Optional codecs remain rejected until enabled by v1 flags. The [`ascii-render` text/ANSI exporter](pre-rendering-and-export.md#terminal-safety) rechecks every glyph with that same predicate and uses tables built with the measured advance check.

The reader accepts adjacent payload ranges and rejects cross-frame payload aliasing, with deterministic tests for both.

The production repertoire preview depends on the [D12 native editor](../plans/desktop-implementation-plan.md#d12-native-editor-vertical-slice) and its [shared-engine preview (UIX-003)](https://github.com/Astraive/asciiwall/issues/164). `crates/ascii-ui` now converts preview frames with the measured glyph table (UIX-003) next to the UIX-006 inspector, editor and Displays view models, but `apps/desktop` does not exist, so no native widget consumes this API yet. The portable `ascii_convert::inspect_repertoire` returns one `RepertoireEntryReport` per candidate scalar (accepted preview with explicit availability state, or a rejection with its index and reason). It is consumed by the `ascii_ui::RepertoireEditor` model (draft text, per-row matcher-identical mask and coverage, preserved space, explicit unavailable/invisible/multi-cell rows, code-point-only rejected rows, stale-draft and apply gating) and by the headless `asciiwall font inspect` command (see the [CLI reference](../cli/command-reference.md)); a native editor should bind to `RepertoireEditor` rather than re-deriving previews.

Each glyph is rasterized with pinned `fontdue 0.9.3` (default features disabled; `hashbrown` enabled, SIMD disabled), centered by advance width and positioned at the configured baseline, then clipped to the cell. Space remains a real measured blank mask. Bounds, coverage-weighted centroid, normalized mean coverage, and four gradient-orientation energy bins come from the resulting mask. The immutable table sorts by measured coverage, then font glyph index, then Unicode scalar.

The SHA-256 table fingerprint includes a descriptor/rasterizer mode version, font bytes, raster size's IEEE-754 bits, cell width/height, baseline, and the canonical sorted scalar repertoire. Reordering the same repertoire does not change the fingerprint. Exact dependency versions and enabled features are recorded in `crates/ascii-convert/Cargo.toml` and `Cargo.lock`.

The glyph descriptor version is 2: its fingerprint now covers normalized X/Y total-variation features
alongside the existing mask-derived measurements.

Before raster-mask allocation, the builder checks encoded input length, glyph count, cell-mask/table bytes, rasterizer scratch, checked work, and cancellation. It returns only a complete table or a typed error; no partial glyphs are published. `GlyphRecord` and `GlyphTable` are intentionally non-`Clone`, so `Clone` cannot implicitly duplicate masks outside the construction budget. Cancellation is polled every 256 cmap/outline work units and mask pixels, plus each raster row. `ttf-parser`/`fontdue` parse and rasterize calls and final sorting are not internally interruptible; checks around them ensure cancellation observed before return yields `Error::Cancelled` rather than a table.

Work accounting separately includes parser preflight and rasterization. The preflight follows the pinned parser's outline expansion and curve subdivision, including composite components, and records a checked edge-traversal estimate per glyph at the requested raster size. For each retained line, it bounds the scalar rasterizer's vertical pixel steps, or horizontal plus vertical steps for a diagonal, with allowances for coordinate rounding and the final pixel update. Each requested scalar is charged, including multiple scalars mapping to the same glyph; bitmap-area and cell work are charged separately. Valid legacy cmap format-2 subtables are validated and budgeted even beside Unicode maps; malformed subtables still fail with typed errors. Estimates that overflow, or total work above the supplied limit, produce typed errors before rasterization. These are conservative work units for the modeled loops, not a wall-clock guarantee.

The raster-byte budget is a checked logical-allocation envelope, not a process-RSS or allocator-metadata limit. Encoded input is charged once alongside masks, table records, rasterizer scratch, and parser/preflight storage. For pinned `fontdue 0.9.3`, the preflight conservatively models 128 bytes per glyph record, 32 bytes per hash-map entry (including capacity slack), 128 bytes per retained outline line, and up to three name-capacity bytes per encoded font byte; its glyph/edge vectors and curve stack are also charged. Checked multipliers, per-input caps, and the total budget reject estimates before `fontdue` parsing/rasterization allocations. The allocation envelope follows the pinned parser/rasterizer layouts and must be revisited when those dependency implementations change; physical allocator overhead is outside the modeled limit.

Version one enforces that repertoire at construction: C0/C1 controls, bidi formatting, combining marks and variation selectors, emoji, CJK, and all other unlisted scalars are rejected before font lookup. Full shaped text, grapheme clusters, CJK width rules, and color emoji require a separate design rather than silently breaking the grid.

### FNT-002 verification evidence

- Historical focused result: `cargo test --locked -p ascii-convert --test repertoire` — 10 tests passed, including all 256 Braille dot patterns at 8×12 and 10×15, complete preset font availability, block alignment/coverage, strict rejections, preview-mask identity, and missing/invisible states.
- The `repertoire` suite also compares the actual ASCII, Unicode block, and one-dot Braille preview masks, coverage, and metrics against the matcher. `sparse_braille_preview_reports_loss_at_subpixel_size` checks that the same one-dot glyph remains present with an empty-coverage mask below the rasterizer's visibility threshold. These tests exercise the engine, not an editor.
- Workspace command: `cargo test --locked --workspace --all-targets` — 165 tests passed across 13 suites in `ascii-core`, `ascii-convert`, and `ascii-media`.
- Quality commands: `cargo fmt --all -- --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings` — passed.
- Cross-frame payload range regression: `cargo test --locked -p ascii-media --test clip_reader accepts_adjacent_frame_payloads_and_rejects_cross_frame_aliasing` covers valid adjacent frame ranges and rejects aliased payloads.

- Executable smoke: a temporary offline path-dependent binary asserted actual `A` preview-mask equality, blank space preservation, and `C` unavailable status. Output: `preview smoke passed: A=Available coverage=Some(0.21764706), space=Available, C=Unavailable`.
- Historical fixture/config evidence for the recorded 10-test run (source-generated, rights-cleared, no downloaded assets): `crates/ascii-convert/tests/support/repertoire_font.rs` SHA-256 `5a9e260b31c2f43eacb758d1bedf2fcb1e5c16289ebabf9faeb3bfe637731868`; `crates/ascii-convert/tests/repertoire.rs` SHA-256 `ff80d09fa511f84a84fa662843382424f530facee9257788662488c1414b2228`.
- Current-main evidence (Windows 11 build 10.0.26300.10248, x86_64, `rustc 1.100.0 (0ef1bc386 2026-11-09)`): `cargo test --locked -p ascii-convert --test repertoire` - 12 passed, adding `inspection_reports_every_entry_with_reasons_and_matcher_identical_previews` (one report per entry in order; ESC, repeat, CJK, emoji, combining and bidi entries rejected with index and reason; accepted previews equal the matcher masks; space preserved; unavailable, invisible and multi-cell states explicit; entry-limit and cancellation publish nothing). `cargo test -p ascii-ui --test repertoire_editor` - 5 passed (rows equal the matcher masks, space preserved, rejected rows show only code points and block apply, failed refresh keeps the last good rows). `cargo test -p asciiwall-cli --test font_inspect` - 8 passed (engine-identical coverage, rejected scalars never echoed, strict mode, stable exit codes, offline/config fail closed). Committed (LF) SHA-256: `crates/ascii-convert/tests/support/repertoire_font.rs` `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`; `crates/ascii-convert/tests/repertoire.rs` `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`; `apps/cli/tests/font_inspect.rs` `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`. macOS/Linux runs are deferred by user decision.

## Contour matching (CNV-009)

`convert_contour` is an explicit structure/aesthetic option alongside density and structural reconstruction. It reuses linear-light normalized patches and calibrated immutable glyph masks, takes a bounded structural top-K shortlist, then reranks those candidates by thresholded tone, oriented contour, and gradient-shape loss. `ContourOptions::new` validates the candidate cap, normalized contrast/edge thresholds, and finite normalized objective weights. Stable ties use score, font glyph index, then scalar. `ContourIdentity` hashes the resolved sampling/crop identity, glyph fingerprint, all thresholds/weights/candidate controls, calibrated colors, patch values, and algorithm version.

Configured foreground/background luminance calibrates both polarities. Target coverage below the contrast threshold is treated as background; edge gradients below the edge threshold are ignored. A patch without any surviving edge uses the explicit empty-background rule: select the least-coverage glyph (then lowest font glyph index), even for a uniform foreground patch. This removes texture by design and can discard tone. The mode emits the configured fixed color pair; candidate-specific palette fitting is not supported. Its higher per-patch cost and deliberate tone loss make it a structure/aesthetic tradeoff, never a universal fidelity upgrade.

The source-generated regressions exercise horizontal and vertical masks (`equal_area_orientation_font()`) and both diagonal orientations (`diagonal_orientation_font()`), plus deterministic selection, endpoint thresholds, identity changes, and the empty-background policy. Matched low/high-threshold runs use identical source/table, sampling and candidate cap; they separately assert silhouette selection, measured tone error, and equal reserved work. Faint texture and uniform light/dark fields verify threshold suppression and background behavior. No external image or runtime asset is used.

Matched comparisons should hold the generated font/table, raster crop and sampling filter, grid/cell size, fixed colors, and candidate limit constant. Report silhouette/orientation agreement, tone error against the unthresholded patch (so suppression is visible), and elapsed or checked work cost as separate measures. `ContourConversion::work_units_bound()` exposes the deterministic shortlist, rerank, and frame-validation bound for matched cost reporting; it does not include shared normalization/sampling. The fixture demonstrates only this controlled synthetic case, not general image quality or speed.

### Contour evidence record

Executed on Windows x64 MSVC with rustc 1.100.0/Cargo 1.100.0: `CARGO_HOME='D:/worktrees/cnv-008-cargo-home-isolated' CARGO_TARGET_DIR='D:/worktrees/cnv-009-contour-target' cargo test --offline --locked -p ascii-convert --test contour_matcher` (6 passed); `cargo fmt --all -- --check`; the same environment prefix with `cargo clippy --offline --locked --workspace --all-targets -- -D warnings`; `python scripts/check-repository.py` (127 Markdown and 3 JSON files). The workflow runs `cargo test --locked --package ascii-convert --test contour_matcher` on its Ubuntu, Windows, and macOS matrix. Matched fixtures use one generated table, 8×12 cell, one-cell contain/box sampling, linear gray input, fixed white-on-black colors, K=2. Tests report threshold tone loss separately from silhouette choice; the returned contour work bound includes shortlist, reranking, and frame-validation ceilings, excluding shared normalization/sampling.

Input fingerprints (SHA-256): `tests/support/synthetic_font.rs` = `b052dfbf80e227d85b0f0a3ba0dfceaed2bf0bc47b1e653661b5c31cc398d270`; `tests/contour_matcher.rs` = `24e420404cffc1a7d20081e783f06eb650cb2d61b3441dfbf8cb8576a02367d2`; `.github/workflows/repository-checks.yml` = `f67db0c4c725788f37822d8bc79bd416641119bb7ba37b7e0b071a656c86de2f`; `src/contour.rs` = `c24c115aed8a66375396faae5d387f831c0e6e27d7453f338f64161b09d1ba7a`; `src/density.rs` = `575c1a59c645a69a60b6d5b87f90e79227b17e1491360a0df6dcd83eb37b124f`; `src/lib.rs` = `b095f8ce8c0fb453df0936a46d31dd814602da22402f32ebbf3b92bb8a20a382`; converter manifest = `41396d81d09ba717454bc8a76c1c35b634136b6352b408850669093512214bd4`; workspace manifest = `5ff5c32ec18a9806226a3445e38afc072eb65ecb4b3b65488c32a7ca06516630`; `Cargo.lock` = `a2c482e2f1b033b44d2a9166610a88046dc2084201678df206ae175e2c77b8f4`; toolchain file = `c3dcaa2e4c0d9b494b33f2d1539f78166c78b3f1355bb68934405d559af4db43`.

Observed toolchain environment: Windows x64 MSVC target `x86_64-pc-windows-msvc`, rustc 1.100.0 (`0ef1bc386`, 2026-11-09), Cargo 1.100.0 (`3acc79c0c`, 2026-11-05), LLVM 23.1.5. Results for this updated branch: contour matcher 6 passed; strict locked workspace Clippy passed; `cargo fmt --all -- --check` passed; repository checker passed (127 Markdown and 3 JSON files).

## Structural matcher evidence

## Density matching

For mask `m_g(p)` in [0,1], coverage is its mean over the cell. Compare the target's normalized luminance against the reconstructed cell luminance, taking foreground and background polarity into account. A hard-coded string such as ` .:-=+*#%@` is only a starter UI preset; actual glyph darkness depends on font and size.

Coverage ties are resolved deterministically. Space is a valid glyph. Sparse masks can become visually invisible at small sizes; `build_glyph_preview` exposes the measured mask and `Invisible` status. `inspect_repertoire` applies it to a whole candidate list and the `font inspect` command presents it; `ascii_ui::RepertoireEditor` presents it as an editor model; only the native widget binding is absent.

## Structure-aware matching

For target luminance patch `P`, glyph mask `M_g`, foreground `F`, and background `B`, structural
reconstruction compares the candidate's linear-light RGB raster
`R_g(p) = B + (F - B) M_g(p)` against sampled color. Its normalized objective combines per-channel
pixel MSE, the CNV-007 descriptor score, mean-coverage error, and an optional glyph-change penalty.
`ConversionSettings::with_reconstruction_weights` validates finite nonnegative weights summing to
one; the default is `(0.70, 0.20, 0.05, 0.05)`. Equal objective scores resolve by font glyph index
and then glyph-table position.

`convert_structural` first uses CNV-007's bounded shortlist, then evaluates this objective for each
shortlisted glyph. Without palette fitting it uses the configured fixed colors. With
`ConversionSettings::with_color_fit`, it reuses CNV-005's candidate-specific fitting path: each
candidate is fit and scored using its own resolved foreground/background pair, and the selected
colors are written to the output cell.

CNV-007 implements bounded structural patch description and deterministic shortlisting. A
`StructuralDescriptor` borrows an already-sampled row-major linear-luminance patch. It converts
each sample `L` to foreground coverage `clamp((L - B) / (F - B), 0, 1)`; equal foreground and
background luminances are rejected. Shortlisting integrates that coverage over the glyph-cell
pixels by area overlap, without a second source-sampling pass or a patch copy. Both patch and
glyph descriptors use mean coverage, clamped X/Y total variation averaged over rows/columns,
and the same zero-padded central-difference orientation bins. Each feature is in `[0, 1]`: the
four edge bins are fractions of total gradient energy, and all four are zero if there is no
edge energy. A constant nonblank patch can still have energy at the cell boundary.

`StructuralScratch` uses absolute coverage difference for tone, half the L1 distance between
the two variation components for shape, and half the L1 distance between the four bins for edge.
Each distance and the weighted score are in `[0, 1]`. Weights must individually be in `[0, 1]`
and sum to one within `1e-9`; the matcher divides by their sum. The candidate count is in
`1..=min(4096, glyph_count)`. Ties are ordered by glyph index, Unicode scalar, then table position.
Successful calls reuse budgeted capacity; errors and cancellation release that storage and
return no partial list. This API is for shortlisting, not detailed reconstruction or color fitting.

The structural semantic descriptor version is 3; its identity distinguishes area-integrated
patch features from the earlier nearest-center projection. The identity covers the sampling key,
source patch dimensions, glyph mask-table fingerprint, normalized candidate controls,
foreground/background luminances, and native and glyph-cell feature values. It identifies the
shortlist, not raw patch content for a later reconstruction cache.

### Shortlist fixture provenance

The public consumer regression `sampled_quality_patches_drive_a_one_candidate_shortlist_in_cell_order`
uses two synthetic equal-density cells from CNV-003's retained quality patches, not a desktop
capture or a handoff fabricated from the expected glyph. Its 16×12 row-major Gray8 raster is
zero except for pixels at `y=6, x=1..=6` and `x=12, y=3..=8` set to 255 (zero-based coordinates).
The raster SHA-256 is `094c294858e748b05cf699301f9bcf2bb3b8f00795ad9d702c6244a7f711e350`.
[`equal_area_orientation_font`](../../crates/ascii-convert/tests/support/synthetic_font.rs)
generates a rights-cleared font from 500×250 (`A`) and 250×500 (`B`) rectangular outlines;
the 452-byte font SHA-256 is `bdbd23704a0ace076b0ca5e1d2ebb9586e76dd12f95ff5a81710f293a4ce1458`.
The test checks both hashes and expects the candidates `A`, `B` in cell order. It uses
`fontdue 0.9.3` (`hashbrown`, default features disabled), `ttf-parser 0.21.1` and `sha2 0.10.9`
as pinned by the converter, with no extra crate features. The fixture settings below are
compact, key-sorted UTF-8 JSON (no final newline), SHA-256
`0d575acc79c3eec7d3eb1068e39622b65f7f77030340ffaf826d7d380287b626`:

```json
{"background":0,"budget":[1000000,2000000,2000000],"candidate_count":1,"cell":[8,12],"filter":"box","fit":"contain","font_size":8,"foreground":1,"glyph_baseline":9,"patch":[8,12],"raster":[16,12],"raster_format":"gray8-srgb-linear-opaque-top-down","repertoire":"BA","surface":[16,12],"weights":[0,0,1]}
```

`descriptor_limits_sampled_cells_share_raster_and_work_limits` uses the same sampling settings
with an all-zero raster (SHA-256
`5d89f056865052bcb89c910d2d62872e029fb273c3db03f8968a52a41593c1b5`) and tone-only weights.
Its 452-byte `synthetic_font(false)` SHA-256 is
`c90ae34f722cdf8d9bc9ee9242fe6c54961bf1e123a999f59290e433666dbef3`.
The conversion uses a fixed black background and a two-color black/white fixed palette in
linear RGB. The test ranks the second cell and charges both retained patches plus the palette:
one patch-store owner, 192 `f32` values, two patch descriptors, two `LinearRgb` values, and one
candidate record (also one byte less). The work bound is `2 × 96 × 9 + 2 × 4 + 2` units
(also one unit less), with extra candidate space for the work-limit case so only work rejects it.
The test reuses the same conversion after rejection and cancellation.

Use `cargo test --locked -p ascii-convert --test structural_matcher` for the integration suite.
The `shortlist` and `descriptor_limits` test filters select the orientation and limit regressions.
The library unit suite also exercises deterministic mid-operation cancellation and scratch recovery.

Main-integration verification: `cargo test --locked -p ascii-convert --test structural_matcher`
passed 15 tests, with the full `ascii-convert` suites (unit, color fit, density, glyph table,
repertoire, sampling) also passing, on Windows 11 build 10.0.26300.10248 x86_64,
`rustc 1.100.0 (0ef1bc386 2026-11-09)`, host `x86_64-pc-windows-msvc`. The fixture hashes above
are asserted by the tests themselves.

### Bounded structural reconstruction (CNV-008)

`convert_structural` accepts an optional previous frame for temporal stability; the previous frame
must have matching glyph-table identity and output dimensions. The configured temporal weight adds
a normalized penalty when a candidate differs from that cell's previous glyph. A zero temporal
weight makes output independent of previous history. Scene-cut detection and deciding when to clear
history remain caller responsibilities; this is a bounded per-cell penalty, not hysteresis or a
global motion model.

Before allocations, the conversion checks the aggregate work bound for density patch extraction,
area-integrated shortlist feature/ranking work, per-candidate RGB reconstruction or palette fitting,
sampling, normalization, and frame validation. It shares one caller budget and cancellation token
across those phases; over-budget or cancelled work returns no partial frame. The default shortlist is
capped at 64 candidates (and never exceeds the CNV-007 hard limit of 4096). The source-generated
equal-density vertical-edge fixture verifies deterministic shape selection, candidate-specific
CNV-005 fitted colors, repeatability, and temporal-weight behavior. It does not claim universal
perceptual superiority or reproduce a cited paper.

Each shortlisted glyph is reconstructed as `R = B + (F - B)M` with its own fitted foreground and
background, then scored as `pixel_mse * reconstruction + descriptor_distance * descriptor +
tone_error * tone + glyph_change * temporal`. Every component is in `[0, 1]`.
`ReconstructionWeights::new` rejects nonfinite weights, weights outside `[0, 1]`, and sums that
differ from one by more than `1e-9`; the default is `0.70 / 0.20 / 0.05 / 0.05`. These are
tunable defaults pending CNV-012 calibration, not universal constants. Equal scores keep the
lower font glyph index, then glyph-table position.

Main-integration verification: `cargo test --locked -p ascii-convert --test structural_matcher`
passed 20 tests (CNV-007 shortlist regressions plus the vertical-edge shape, fit-work cap,
temporal-weight, total-work preflight, and weight-validation cases) on Windows 11 build
10.0.26300.10248 x86_64, `rustc 1.100.0 (0ef1bc386 2026-11-09)`, host `x86_64-pc-windows-msvc`.
SHA-256: `structural.rs` `4d24ff99aa9ea386f9999738ef0fea7a73958e591b5b1516631bba47da432292`,
`tests/structural_matcher.rs` `17cc10ba31f98c2fec71b1e56540161b71d68ac4a8c9f1c6fa6cb4f6eb935405`,
source-generated font fixture `tests/support/synthetic_font.rs`
`b77dc05dea837a4abcc03f20d6412290640d22a7885daf8a1783d7da5ab8476b`.

## Temporal stabilization

A prior glyph can be retained when the new candidate's improvement is smaller than a hysteresis threshold. Make the threshold sensitive to time and local motion so noise is reduced without freezing legitimate changes. Clear history on scene cuts, seek, source change, font/grid change, and decode discontinuity. A global high penalty may look stable while destroying moving detail; measure both stability and reconstruction quality.

Implemented by `TemporalStructuralConverter` (CNV-010); the metric table and reset/generation rules
are in [temporal structural conversion](conversion-pipeline.md#temporal-structural-conversion-cnv-010).
Evidence on Windows 11 x64 MSVC, rustc/Cargo 1.100.0: `cargo test -p ascii-convert --test temporal
--test temporal_boundaries` (filters `motion_response`, `reset_matrix`, `stale_completion` select the
structural sequence cases). Fixture SHA-256:
`tests/temporal/structural.rs` `2725a8473d1d686848bc665d8cf7ac21e8093023d76c4245b6163ec35a9434dc`,
`tests/support/synthetic_font.rs` `4209595b7463f09ba0e602010194e89c5e6a1c4f33cff86ffa6cf558b81a9b4d`.
macOS/Linux deferred by user decision.

## Font portability

A package refers to a bundled engine font id or a licensed package font asset. A creator's system-font path is not portable and must never appear in a public package. Export detects missing or nonredistributable fonts and offers replacement or a baked raster output. Retain font licenses and reserved-name constraints where applicable. [S53](../research/source-register.md#s53)

Implemented in `ascii-convert` (`font_portability`): `plan_portable_export` accepts only bundled engine font IDs or package assets that carry a digest, provenance and a license with identifier, text and reserved names, and whose `font_redistribution` permission is `Permitted`. The artwork license is recorded separately and never grants font redistribution. System paths, missing assets, restricted or unknown-permission fonts are returned as issues with replace, relink and baked-raster alternatives; nothing is bundled or substituted silently, and the resulting `PortableFontReceipt` contains no filesystem path. `validate_replacement` requires the replacement to cover the recipe repertoire and match cell width, height and baseline. `plan_font_change` invalidates matching caches on any glyph-table fingerprint change: `Equivalent` mode recomputes the grid and may claim equivalence, while `StylisticReuse` keeps the grid, is labelled `stylistic-grid-reuse` and never claims equivalence. Evidence: `cargo test -p ascii-convert --test font_portability` on Windows 11 x64 with the synthetic rights-cleared fixtures from `tests/support/synthetic_font.rs`.

Changing a font changes glyph matching, not just presentation. Reusing a grid with a different font is an explicit stylistic operation; recomputation is necessary when the user asks for conversion-equivalent output.
