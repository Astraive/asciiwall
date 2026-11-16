# Glyph matching, fonts, and character sets

## Glyph table

Build an immutable glyph table from a font fingerprint, raster size, cell dimensions, baseline, glyph repertoire, and rendering mode. Rasterize masks with the chosen font library, then store coverage, bounding box, centroid, edge-orientation features, and the mask itself. Rasterization support is not equivalent to text shaping support. [S26](../research/source-register.md#s26)

### Executable font-table contract

`ascii-convert::build_glyph_table(font_bytes, charset, config, budget, cancellation)` builds one row-major, 8-bit coverage mask per requested Unicode scalar. It maps scalars through the font's character map without shaping; duplicate/control scalars and missing glyphs are typed errors. `GlyphConfig` requires finite positive raster size, nonzero cell dimensions, and a baseline no lower than the cell's bottom edge.

Each glyph is rasterized with pinned `fontdue 0.9.3` (default features disabled; `hashbrown` enabled, SIMD disabled), centered by advance width and positioned at the configured baseline, then clipped to the cell. Space remains a real measured blank mask. Bounds, coverage-weighted centroid, normalized mean coverage, and four gradient-orientation energy bins come from the resulting mask. The immutable table sorts by measured coverage, then font glyph index, then Unicode scalar.

The SHA-256 table fingerprint includes a descriptor/rasterizer mode version, font bytes, raster size's IEEE-754 bits, cell width/height, baseline, and the canonical sorted scalar repertoire. Reordering the same repertoire does not change the fingerprint. Exact dependency versions and enabled features are recorded in `crates/ascii-convert/Cargo.toml` and `Cargo.lock`.

Before raster allocation, the builder checks encoded font length, glyph count, cell-mask/table bytes, rasterizer scratch, total work, and cancellation. It returns a complete immutable table or a typed error; it never publishes partial glyphs. The current renderer is a single-scalar mask rasterizer, not a shaping engine, and it does not infer support for grapheme clusters or variable-width text.

Version one supports printable ASCII and curated single-cell Unicode sets such as blocks and braille. Reject control characters, combining sequences, bidirectional controls, and unsupported variable-width/emoji glyphs from strict single-cell packages. Full shaped text, grapheme clusters, CJK width rules, and color emoji require a separate design rather than silently breaking the grid.

## Density matching

For mask `m_g(p)` in [0,1], coverage is its mean over the cell. Compare the target's normalized luminance against the reconstructed cell luminance, taking foreground and background polarity into account. A hard-coded string such as ` .:-=+*#%@` is only a starter UI preset; actual glyph darkness depends on font and size.

Coverage ties are resolved deterministically. Space is a valid glyph. Sparse masks can become visually invisible at small sizes, so the repertoire editor should show actual rasterized previews rather than only Unicode labels.

## Structure-aware matching

For target patch `P`, glyph mask `M_g`, foreground `F`, and background `B`, reconstruct `R_g(p)=B+(F-B)*M_g(p)`. A proposed score is:

```text
score(g) = w_pixel * mean_squared_error(P, R_g)
         + w_edge  * edge_descriptor_distance(P, M_g)
         + w_tone  * abs(mean(P) - mean(R_g))
         + temporal_penalty(g, previous_glyph)
```

First shortlist candidates by coverage and rough orientation; then evaluate the detailed score. Solve or choose foreground/background before comparing candidates consistently. Weights are normalized and benchmarked, not arbitrary magic quality constants. Per-channel least-squares color fitting is a later quality option, with clamping and degenerate-mask handling.

### Implemented bounded descriptor shortlist

`ascii-convert` now exposes `StructuralDescriptor`, `StructuralWeights`, `StructuralSettings`,
`StructuralIndex`, `StructuralScratch`, and a borrowed `StructuralShortlist` for the cheap
pre-reranking stage only. `StructuralDescriptor::from_luminance` converts a row-major
linear-luminance patch into normalized ink coverage with
`(luminance - background) / (foreground - background)`, clamped to `[0, 1]`; this preserves the
same mask polarity for light-on-dark and dark-on-light conversion.
Patch dimensions are bounded by the shared `PatchDimensions` contract (at most 64×64 samples).
Each patch sample represents its rectangular subcell footprint. The descriptor box-integrates those
available values by exact overlap onto measured glyph-cell pixels, then computes the mean absolute
central-difference gradient and zero-padded orientation bins with the same geometry and normalization
as immutable glyph masks. Equivalent proportionally upsampled patches retain the same feature scale;
this integration cannot reconstruct source detail absent from a patch, including detail discarded by
nearest sampling.
A zero-coverage patch has zero gradient and four zero orientation components; nonzero constant
coverage retains the same zero-extended cell-boundary gradients as glyph masks.

`StructuralWeights::new` accepts finite nonnegative coverage/tone, gradient/shape, and
orientation/edge weights with a positive total, then normalizes them to sum to one. Each feature
distance and the weighted shortlist score is in `[0, 1]`; a blank-vs-blank orientation distance is
zero, and a blank-vs-oriented distance is one. Default weights (`0.5`, `0.25`, `0.25`) are an
initial shortlist heuristic, not universal quality constants or a replacement for corpus tuning.

`StructuralIndex::build` measures all glyph masks and `shortlist` returns at most the validated
candidate cap. The cap must be between 1 and 4096 and no greater than the measured table's glyph
count; a larger-than-table cap is an explicit invalid-configuration error, never a silent clamp or
empty shortlist. Equal scores are ordered by font glyph index, Unicode scalar, then table position.
`StructuralScratch` reserves bounded candidate and heap buffers once for reuse across patches;
the returned shortlist borrows that scratch until the next ranking call. Index descriptor storage,
both scratch buffers, and their owner metadata are charged to the supplied byte budget. Descriptor
and rank work are checked against the work
budget, and cancellation is polled in bounded mask, patch, and glyph intervals and after final
candidate ordering before publication. No partial index or shortlist is returned after cancellation.

The SHA-256 `StructuralIdentity` includes descriptor version, a content fingerprint of the
canonically ordered measured masks and their scalar/glyph-index mapping, patch dimensions, normalized
feature weights, and candidate cap. Charset input order does not change this canonical mask-set
identity; changing a measured mask or repertoire does. It identifies the reusable glyph-descriptor
index and shortlist controls, not a particular target patch; any cache of target descriptors or
shortlist results must additionally key the target samples and foreground/background luminance. The
candidate score is only a cheap coverage/gradient/orientation distance. It does not reconstruct a
glyph, solve colors, or compute the pixel-error/temporal objective described above; those remain the
responsibility of the later structural reranker.

Orientation regressions use a rights-cleared local TrueType fixture with distinct horizontal,
vertical, and opposite-diagonal glyph masks. The test builds an 8×12 measured cell at raster size 8
with an 8×12 patch; its exact mask-to-mask orientation shortlist uses a one-candidate cap. The fixture
is generated from constants in `crates/ascii-convert/tests/support/synthetic_font.rs`, with no
network-fetched font asset; its rasterizer is the crate's pinned `fontdue` 0.9.3. Run
`cargo test -p ascii-convert --test structural_matcher` for the deterministic descriptor regressions.

CNV-007 evidence: `CARGO_HOME='C:/Users/gskne/.cargo-cnv007' cargo test -p ascii-convert --test structural_matcher` passed all 12 tests on Windows 10 x64 (`x86_64-pc-windows-msvc`, Rust 1.100.0, commit `0ef1bc386`). The rights-cleared fixture source SHA-256 is `468dc45418adf2c4a207e437b7005e7e0435557dfa9b996ffea89f05a12d6a89`. Its canonical UTF-8 orientation configuration, hashed without a trailing newline, is `fixture=synthetic_orientation_font;raster_size=8;cell_width=8;cell_height=12;baseline=9;repertoire=space,H,V,slash,backslash;patch_width=8;patch_height=12;candidate_cap=1;weights_coverage=0;weights_gradient=0;weights_orientation=1;foreground_luminance=1;background_luminance=0`; SHA-256 `5c02b040baa982666844f7ec680a651526805a590d86dde4d36f912ad0b8e4ef`.

## Temporal stabilization

A prior glyph can be retained when the new candidate's improvement is smaller than a hysteresis threshold. Make the threshold sensitive to time and local motion so noise is reduced without freezing legitimate changes. Clear history on scene cuts, seek, source change, font/grid change, and decode discontinuity. A global high penalty may look stable while destroying moving detail; measure both stability and reconstruction quality.

## Font portability

A package refers to a bundled engine font id or a licensed package font asset. A creator's system-font path is not portable and must never appear in a public package. Export detects missing or nonredistributable fonts and offers replacement or a baked raster output. Retain font licenses and reserved-name constraints where applicable. [S53](../research/source-register.md#s53)

Changing a font changes glyph matching, not just presentation. Reusing a grid with a different font is an explicit stylistic operation; recomputation is necessary when the user asks for conversion-equivalent output.
