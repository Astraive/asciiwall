# builtin-mono

| Field | Value |
| --- | --- |
| Face ID | `builtin-mono` |
| Family / style | AsciiWall Builtin Mono, Regular |
| Design version | 1 (`BUILTIN_MONO_DESIGN_VERSION`) |
| Format | Bitmap source data compiled into `ascii-convert`. No font file exists. |
| Source | [`crates/ascii-convert/src/builtin_font.rs`](../../crates/ascii-convert/src/builtin_font.rs), table `DESIGN` |
| Coverage | Printable ASCII, U+0020 to U+007E (95 glyphs) |
| Author / copyright | Astraive, original design authored for this repository (2026) |
| Licence | MIT, the repository [`LICENSE`](../../LICENSE) |
| Reserved font name | None |
| Third-party data | None. The glyphs were drawn for AsciiWall and are not derived from another font. |
| Embedding in exports | Permitted. Baked clips, rendered video and packages may carry its glyphs. |
| Redistribution in installers and packages | Permitted under MIT |
| Required notice per artifact | None beyond the MIT notice that ships with the application |

## Identity

The face has no file to hash. A glyph table built from it is identified by a SHA-256 over the face ID, the design version, a digest of the complete `DESIGN` table, the rasterization rule (`builtin-mono-area-coverage-v1`), the cell geometry and the repertoire. Changing any glyph changes every fingerprint. A design change must also bump the design version.

For the `bake` repertoire ` .:-=+*#%@` at the 8x12 cell with baseline 9, the fingerprint is `d7881eb8aad939690678d8f9060a04cc8cfaa0075053513a05d9c047722833be`. This is pinned in `crates/ascii-convert/tests/builtin_font.rs`.

## Rasterization

Each glyph is 5 columns by 7 cap-height rows plus 2 descender rows. It sits in a 7x10 design cell with one blank column on each side and one blank row above. The design cell is mapped onto the requested cell with exact integer area coverage, rounded half up to 0 to 255. The result depends only on the inputs above, never on the host.
