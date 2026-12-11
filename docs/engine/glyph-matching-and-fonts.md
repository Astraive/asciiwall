# Glyph matching, fonts, and character sets

## Glyph table

Build an immutable glyph table from a font fingerprint, raster size, cell dimensions, baseline, glyph repertoire, and rendering mode. Rasterize masks with the chosen font library, then store coverage, bounding box, centroid, edge-orientation features, and the mask itself. Rasterization support is not equivalent to text shaping support. [S26](../research/source-register.md#s26)

### Executable font-table contract

`GlyphRepertoire::from_preset(GlyphRepertoirePreset::{PrintableAscii, BlockElements, BraillePatterns, AllSupported})` creates named printable ASCII (U+0020–U+007E, including space), Unicode blocks (U+2580–U+259F), Braille (U+2800–U+28FF), or the combined set. `GlyphRepertoire::new(&str)` accepts validated subsets, sorts them canonically, and reports deterministic duplicate/unsupported failures as `Error::Glyph { character, reason }`. The public `is_supported_single_cell_scalar` predicate is the shared scalar contract; `build_glyph_table` accepts only `&GlyphRepertoire`, so raw strings cannot bypass validation.

Font lookup is direct and substitution is disabled. A missing cmap entry returns scalar-specific `GlyphUnavailable`; an advance wider than `cell_width` returns `MultiCellMetrics`. `GlyphMetrics::cell_classification(cell_width)` exposes the retained record's measured single-cell/multi-cell classification.

`build_glyph_preview` rasterizes one supported scalar through the same glyph-table path and returns row-major 8-bit coverage plus its mean. Its state is `Available`, `Unavailable`, `Invisible`, or `MultiCell`; space remains `Available` with its real blank mask, and unavailable/multi-cell glyphs have no mask. No fallback/tofu mask is synthesized.

The bounded `ascii-media::parse_ascii_clip` reader validates complete uncompressed v1 clips, including glyph entries through the shared strict-scalar predicate, frame index, payload ranges, CRC-32, glyph references, and decoded-memory bounds. Optional codecs remain rejected until enabled by v1 flags. The [`ascii-render` text/ANSI exporter](pre-rendering-and-export.md#terminal-safety) rechecks every glyph with that same predicate and uses tables built with the measured advance check.

The reader accepts adjacent payload ranges and rejects cross-frame payload aliasing, with deterministic tests for both.

The production repertoire preview depends on the [D12 native editor](../plans/desktop-implementation-plan.md#d12-native-editor-vertical-slice) and its [shared-engine preview (UIX-003)](https://github.com/Astraive/asciiwall/issues/164). Neither `crates/ascii-ui` nor `apps/desktop` exists in this branch, so the editor preview/coverage UI does not consume this API yet.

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

## Density matching

For mask `m_g(p)` in [0,1], coverage is its mean over the cell. Compare the target's normalized luminance against the reconstructed cell luminance, taking foreground and background polarity into account. A hard-coded string such as ` .:-=+*#%@` is only a starter UI preset; actual glyph darkness depends on font and size.

Coverage ties are resolved deterministically. Space is a valid glyph. Sparse masks can become visually invisible at small sizes; `build_glyph_preview` exposes the measured mask and `Invisible` status, but no editor currently consumes that API.

## Structure-aware matching

For target patch `P`, glyph mask `M_g`, foreground `F`, and background `B`, reconstruct `R_g(p)=B+(F-B)*M_g(p)`. A proposed score is:

```text
score(g) = w_pixel * mean_squared_error(P, R_g)
         + w_edge  * edge_descriptor_distance(P, M_g)
         + w_tone  * abs(mean(P) - mean(R_g))
         + temporal_penalty(g, previous_glyph)
```

First shortlist candidates by coverage and rough orientation; then evaluate the detailed score. Solve or choose foreground/background before comparing candidates consistently. Weights are normalized and benchmarked, not arbitrary magic quality constants. Per-channel least-squares color fitting is a later quality option, with clamping and degenerate-mask handling.

CNV-007 implements bounded structural patch description and deterministic shortlisting. A
`StructuralDescriptor` borrows an already-sampled row-major linear-luminance patch and
area-integrates its samples onto glyph-cell pixels using checked overlap geometry, without a second
sampling pass or patch copy. It derives foreground/background-normalized coverage, X/Y total
variation, and four-bin edge orientation.
`StructuralScratch` ranks at most 4096 candidates, ordered by weighted score, glyph index, Unicode
scalar, and table position. Candidate count and weights are validated; retained scratch and work are
budgeted, cancellation yields no partial result, and the semantic identity includes sampling,
glyph-table, descriptor, weight, and shortlist inputs. This is a shortlist API, not detailed pixel
reconstruction or color fitting.

The structural semantic descriptor version is 3; its identity distinguishes area-integrated patch
features from the earlier nearest-center projection.

## Temporal stabilization

A prior glyph can be retained when the new candidate's improvement is smaller than a hysteresis threshold. Make the threshold sensitive to time and local motion so noise is reduced without freezing legitimate changes. Clear history on scene cuts, seek, source change, font/grid change, and decode discontinuity. A global high penalty may look stable while destroying moving detail; measure both stability and reconstruction quality.

## Font portability

A package refers to a bundled engine font id or a licensed package font asset. A creator's system-font path is not portable and must never appear in a public package. Export detects missing or nonredistributable fonts and offers replacement or a baked raster output. Retain font licenses and reserved-name constraints where applicable. [S53](../research/source-register.md#s53)

Changing a font changes glyph matching, not just presentation. Reusing a grid with a different font is an explicit stylistic operation; recomputation is necessary when the user asks for conversion-equivalent output.
