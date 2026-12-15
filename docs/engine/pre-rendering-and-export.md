# Pre-rendering, baking, and export behavior

## Export targets

| Target | Preserves | Loses or restricts |
| --- | --- | --- |
| `.txt` | printable character grid | font, colors, motion, exact aspect on arbitrary viewers |
| `.ans` | approved ANSI color codes + characters | consistent terminal palette/font, live effects |
| PNG | exact rasterized still under chosen renderer | editability and motion |
| SVG | optional outlined/raster-safe still in a later phase | font portability unless outlines are used; added attack surface |
| `.ascii-clip` | glyph ids, cell colors, timestamps | original source detail and arbitrary grid resampling |
| video | rendered appearance and timing | conversion-level editing and live interaction |
| `.asciiwall` | portable recipe/assets/licenses | machine-specific permissions and assignments |

SVG is a future export option, not a default import path. Avoid accepting arbitrary external-resource SVG documents without a separate safe rasterization design.

## Bake specification

A bake job records input package/project digest, output resolution, cell grid, font identity, algorithm version, seed, start/end time, rational FPS, renderer backend, color target, effect settings, and interaction policy. Export uses a deterministic synthetic timeline rather than wall-clock scheduling.

For live interactions choose: no interaction, a synthetic demonstration, or an explicitly supplied event track. Do not capture the user's actual desktop/window activity automatically. Rendered video gets a notice that font and density are baked.

## Codec policy

List actual available encoders and supported containers from the shipped build. Do not advertise H.264, AV1, alpha video, or lossless encoding solely because a container name is available. Codec/library choices and redistribution conditions need separate review. [S33](../research/source-register.md#s33)

Keep audio off unless the user selects an explicit supported audio mode. Explain whether export drops, retains, or re-encodes audio. A silent visual-only release is acceptable when clearly specified.

## Execution

Run exports as cancellable low-priority jobs with bounded memory and temporary output. For each timestamp, evaluate simulation, conversion if required, effects, render, read back only what is needed, and encode. Do not try to run export faster by skipping stateful simulation steps.

Write a temporary file in the destination filesystem, validate the completed result, then rename atomically when supported. Cancellation must not overwrite an existing output. A forced overwrite flag must be explicit in CLI and confirmed in UI.

### Bake jobs (`ascii_runtime::bake`)

`BakeSpec::new` validates a bake specification before any job runs: input package/project digest, output pixels and cell grid, font identity, algorithm version (`BAKE_ALGORITHM_VERSION`), seed, rational start/end (`BakeTime`), rational FPS, simulation Hz, renderer backend, color target, effect-settings digest, and an `InteractionPolicy`. Start must be strictly before end, the frame count (`ceil((end - start) * fps)`) is bounded by `MAX_BAKE_FRAMES`, and all timeline arithmetic is exact integer rational math.

`run_bake` walks a synthetic timeline: frame `n` is at exactly `start + n / fps` seconds and needs fixed simulation step `floor(n * hz / fps)` counted from the bake start. Before each frame the runner calls `BakeEvaluator::advance_step` once for every intermediate step, in order, so a faster or slower encoder never skips a stateful step or a permitted event. No wall clock, sleep or encoder timing is read; cancellation is polled before every step and frame, and a cancelled or failed job returns no receipt.

Interaction is `None`, `SyntheticDemonstration`, or an `EventTrack` described by an `EventTrackManifest`. A manifest requires explicit `EventTrackPermission::Granted`, at most `MAX_EVENT_TRACK_EVENTS` events and ordered steps, and the spec rejects tracks with events after the last baked step. There is no live-capture variant: the bake never records desktop, window or session activity. All rejections occur before job execution.

`BakeReceipt` carries the validated spec, frames encoded, steps evaluated, and the limitations (`FontAndDensityBaked`, `SourceDetailNotRecoverable`, `NotEditable`, `LiveInteractionNotRetained`) that rendered output must disclose. Codec selection, container writing, GUI wiring and CLI wiring are separate tickets; this layer is portable (no OS APIs).

Verification: `cargo test -p ascii-render --test export_pipeline bake -- --nocapture` (tests `deterministic_bake`, `simulation_steps`, `interaction_policy` plus validation/cancellation/receipt) on Windows 11 x64 with the in-repo synthetic font and the starfield scene (seed `0x154`, 60 Hz); macOS/Linux deferred by user decision.

### Video export pipeline (`ascii_render::export_video`)

Implemented (VID-013). `ascii_media::video_encoder_capabilities()` enumerates the encode combinations of the exact build; `VideoEncoderCapabilities::check` rejects a requested `VideoEncodeMode` with a distinct error (`NoEncoderAvailable`, `ContainerUnsupported`, `CodecUnsupported`, `PixelFormatUnsupported`, `ProfileUnsupported`, `AlphaUnsupported`, `LosslessUnsupported`, `AudioModeUnsupported`), and `check_frame_rate` adds `FrameRateUnsupported`. Nothing is advertised from a container name. Audio is `VideoExportAudio::Off` (visual-only).

Shipped encoders (pure Rust, no FFmpeg, no new dependencies; doctor prints one `encode:` line each):

| Encoder | Container / codec | Pixels | Timing | Limits |
| --- | --- | --- | --- | --- |
| `gif` (`GifFrameEncoder` + `GifMuxer`) | GIF89a, in-crate LZW, per-frame local palette, loops forever | RGB8; a frame with at most 256 colors is exact, a busier one is reduced by a deterministic median cut over a 15-bit histogram | 10 ms delays rounded cumulatively (each frame start within 5 ms of the exact rational time, no drift) | at most 50 fps (players clamp delays under 20 ms), at least one frame per 655 s, 65,535 px per side |
| `apng` (`ApngFrameEncoder` + `ApngMuxer`) | APNG, deflate via `png` 0.18.0, own `acTL`/`fcTL`/`fdAT` muxer, loops forever | lossless RGB8, opaque | exact rational `fcTL` delays (16-bit fraction) | rates whose reduced `den/num` fits 16 bits |

`export_video` validates geometry and pixel format (`Yuv420P8` with even sides or `Rgb8`), then capabilities and the frame rate, and only then opens an encoder, so an unavailable mode returns a capability error before any output is touched. Frames come from a `VideoFrameSource`, are rendered one at a time into a ledger-reserved RGBA readback buffer and converted for the encoder (premultiplied RGBA to RGB, or BT.709 limited-range 4:2:0). Timestamps are exact: one tick per frame in a `fps_denominator / fps_numerator` second time base. The `FrameEncoder` contract has input backpressure (`SendOutcome::Full`), delayed output and `finish_input` followed by draining until `ReceiveOutcome::Finished`. In-flight frames and packets are charged to a `ByteLedger` (`BudgetDenied`), in-flight frames are capped (`InFlightLimit`), and a frame that never returns is an `Encoder` failure.

Every packet carries the SHA-256 of the picture a decoder must reconstruct. After draining, the target is finalized and reopened with an independent decoder (`probe_gif`: `gif` 0.14.0; `probe_apng`: `png` 0.18.0); dimensions, time base, frame count, loop flag, exact timeline and every decoded picture's digest must match before a `VideoExportReceipt` exists (`verified_picture_digests`). The GIF probe does not enable `gif`'s `check_lzw_end_code`: in 0.14 it reports a missing end code for valid streams depending on read chunking, so the importer does not use it either; the encoder's LZW stream is instead checked by a strict reference decoder in the unit tests. `Canceled`, encoder, target (disk full) and validation failures abort, return no receipt and release every reservation.

Not shipped: H.264, VP9, AV1, alpha video and audio. Their capability errors name the real inventory. Verification: `cargo test -p ascii-media --test animated_export` and `--lib animated_gif` (round trips through the probes and this crate's animation importer, deterministic quantization, many frame sizes, truncation, backpressure), `cargo test -p ascii-render --test export_pipeline -- video codec` on Windows 11 x64; macOS/Linux deferred by user decision.

## Terminal safety

Plain-text output contains only supported printable glyphs and structural LFs; unsafe glyph-table entries are rejected rather than copied into output. ANSI output emits only engine-generated approved color sequences and printable glyph data. Package metadata is never printed as raw escape codes. Do not embed OSC hyperlinks, clipboard sequences, terminal title changes, or arbitrary control strings from user content.

`ascii-render` implements headless `.txt` and `.ans` serialization from an `ascii-core` frame and its bound `ascii-convert` glyph table. It returns a complete owned byte buffer, logical `GridSize`, and static target-loss notice. Frame/table identity, glyph indices, and glyph safety are rechecked at the export boundary. Metadata, identifiers, and source names are not serialized. The library does not select or write a destination. The `asciiwall convert` command wires `.txt` and `.ans` through this exporter (`--format txt|ansi`, `--ansi-palette`), publishes only complete output through a staged no-clobber write (`--overwrite` to replace; the original is preserved on error or cancellation), keeps artwork and JSON status off the same stdout, and surfaces the target loss and terminal-appearance notices in `--json` and `--verbose` output. File outputs now publish through the shared VID-014 transaction (see Transactional export and receipts); the exporter's contract is unchanged.

`ExportOutput::terminal_appearance_notice()` is `None` for text and returns a static notice for
each ANSI mode. Truecolor can be affected by terminal color-management and display settings; ANSI16
and ANSI256 appearance depends on the terminal palette and color management. This is export
metadata, not a guarantee of how a particular terminal will render the output.

Both targets preserve one glyph per grid column, use LF between rows, and include exactly one final LF. Glyph records carry individual Unicode scalars, not strings. The strict repertoire is printable ASCII (`U+0020`–`U+007E`), block elements (`U+2580`–`U+259F`), and Braille patterns (`U+2800`–`U+28FF`); C0/C1 controls, bidi formatting controls, combining marks, and out-of-repertoire multi-cell characters are rejected. Export rechecks each glyph through the public `ascii_convert::is_supported_single_cell_scalar` predicate. The table builder also rejects a supported glyph whose measured advance exceeds the configured cell width.

ANSI emits only engine-generated SGR color sequences (`ESC [` … `m`), begins with `ESC[0m` to clear inherited styles, and resets with `ESC[0m` before each row's LF. Supported modes are ANSI16, xterm-256, and truecolor. ANSI16 uses its conventional 16-color palette. ANSI256 selects from those 16 colors, the xterm 6×6×6 cube, and the 24-step grayscale ramp. In linear-light sRGB, the exporter composites the background over opaque black, then the foreground over that flattened background before encoding both results as sRGB8. Truecolor emits these channel values directly; palette modes choose the nearest entry in encoded-sRGB RGB distance, breaking ties by lower palette index. No ANSI mode retains alpha. Target notices disclose source-font and motion/live-effect loss and viewer/terminal cell-aspect dependence; ANSI notices also report alpha flattening and, where applicable, quantization and terminal-palette dependence.

Each export checks the complete output length against `Budget::max_frame_bytes`, checks work against `Budget::max_work_units`, polls the shared cancellation token, and returns typed errors without exposing partial bytes. For `n` cells and `g` glyph entries, estimated work is `3n + g` for text and truecolor, `67n + g` for ANSI16, and `75n + g` for ANSI256. These estimates include frame validation, sizing, serialization, glyph validation, and palette candidate-distance evaluations in both ANSI encoding passes (16 candidates per ANSI16 color and 18 per ANSI256 color).

### Focused export-boundary guard verification

The original VID-010 draft recorded the following focused run at `e58ce4e`:

```sh
CARGO_HOME='D:/.worktrees/asciiwall/cargo-home-vid010' CARGO_TARGET_DIR='D:/.worktrees/asciiwall/target-vid010-export-guard-tests' cargo +1.100.0 test --locked -p ascii-render --lib export::tests::invalid_export_glyphs_return_indexed_errors -- --exact
```

Result: 1 passed (1 suite, 2 filtered, 0.01s).

Environment: Windows 11 build 10.0.26300.9974, x86_64; `rustc 1.100.0 (0ef1bc386 2026-11-09)`, host `x86_64-pc-windows-msvc`; Cargo `1.100.0 (3acc79c0c 2026-11-05)`.

SHA-256 of the historical sources:
- `crates/ascii-render/src/export.rs` (validator and focused test): `f70ad4cafdc3234c550ddc1583a63e822721cac1e6ec20ee148d16aaa8f03bfb`
- `crates/ascii-render/tests/support/synthetic_font.rs` (included unit-test fixture source): `4a1baa8158dee1addcae7a7edafeee1c5bdecc3e1ad51e07cee0b597717fd34f`

### Export pipeline verification on main integration

The rebased VID-010 integration ran the full export pipeline and unit suites:

```sh
cargo test --locked -p ascii-render --test export_pipeline
cargo test --locked -p ascii-render --lib
```

Result: `export_pipeline` 9 passed (including `terminal_safety` and `text_ansi_golden`); library unit tests 13 passed, 1 ignored.

Environment: Windows 11 build 10.0.26300.10248, x86_64; `rustc 1.100.0 (0ef1bc386 2026-11-09)`, host `x86_64-pc-windows-msvc`; Cargo `1.100.0 (3acc79c0c 2026-11-05)`.

SHA-256 of the verified sources and fixture:
- `crates/ascii-render/src/export.rs`: `174c1999601eb08619cb1a7f46c55eb3fda36c58a4f89f93469eb3c5eec642eb`
- `crates/ascii-render/tests/export_pipeline.rs` (golden bytes and terminal-safety payloads): `eafb243d89c0dbfffb1f99d9528be38c6ee4b6e3efba290673d289016b4662f4`
- `crates/ascii-render/tests/support/synthetic_font.rs` (synthetic font fixture generator): `4a1baa8158dee1addcae7a7edafeee1c5bdecc3e1ad51e07cee0b597717fd34f`

### Export pipeline verification at `c9f9869c` plus CLI wiring

```sh
cargo test --locked -p ascii-render --test export_pipeline
cargo test --locked -p ascii-render --lib
cargo test -p asciiwall-cli --test standalone_convert
```

Result: `export_pipeline` 19 passed (including `terminal_safety`, `text_ansi_golden`, `png_golden`, `png_failures`); `ascii-render` library 23 passed, 2 ignored; `standalone_convert` 27 passed, 1 ignored GPU test.

Environment: Windows 11 build 10.0.26300.10248, x86_64; `rustc 1.100.0 (0ef1bc386 2026-11-09)`, host `x86_64-pc-windows-msvc`; Cargo `1.100.0`. macOS/Linux runs are deferred by user decision.

SHA-256 of the committed (LF) sources: `crates/ascii-render/src/export.rs` `9261ed68c944474ece3c4a9c861843a9b250557c7be68f60a3c9ba89f849fc52`; `crates/ascii-render/tests/export_pipeline.rs` `d8519f4db4094415898657371b1dfe38ef20b1340c668d97877fe07ef735c36e`; fixture generator `crates/ascii-render/tests/support/synthetic_font.rs` `4a1baa8158dee1addcae7a7edafeee1c5bdecc3e1ad51e07cee0b597717fd34f`.

### PNG still export (VID-011)

`Renderer::write_png_with_receipt` renders one `AsciiFrame` through the render owner's offscreen contract (the same glyph atlas, cell buffer and shader as presentation) and writes an 8-bit sRGB RGBA PNG with an explicit sRGB rendering-intent chunk. Pixels are straight-alpha sRGB bytes, independent of any terminal palette or display profile; cell backgrounds must be opaque (`NonOpaqueBackground` otherwise) and foreground alpha is blended into them.

- Bounds: texture, padded readback, encoder and pre-commit validation scratch are charged to the caller's `Budget` and the device's 2D/buffer limits before any GPU allocation. Zero or oversized outputs fail with typed errors; only the unpadded rows of the readback are encoded, so row padding is never written as pixels.
- Fonts: the frame's glyph-table id must equal the renderer's table fingerprint. A different or missing font is a typed `GlyphTableMismatch`; the exporter never rematches or substitutes. To use another font, reconvert with that font's table (or export `.txt`/`.ans`/video baked output instead).
- Commit: the PNG is encoded into a bounded in-memory buffer, decoded again (dimensions, RGBA8 format, sRGB intent, every pixel row against the readback, stream termination) and only then written to the destination writer. Cancellation, device loss/failure, readback failure and validation failure return typed `PngExportError` values and leave the writer untouched, so a VID-014 transaction can keep its temp-file/rename handling. `write_png` (unvalidated streaming) is unchanged and may leave a partial stream on error.
- Receipt (`PngExportReceipt`): pixel dimensions, grid columns/rows, cell size, glyph-table (font) fingerprint, renderer id with shader revision, graphics backend, `PngColorTarget::Srgb8Rgba`, encoded length, and a fidelity note stating that PNG preserves rasterized appearance under the recorded renderer/backend/font but loses editability and motion.

Evidence (Windows 11 x64, `rustc 1.100.0`, NVIDIA GeForce RTX 3050 Laptop GPU, Vulkan backend, driver 621.24): `cargo test -p ascii-render --test export_pipeline png_ -- --nocapture` (`png_golden`, `png_failures`). Fixture: 2x2 grid of the 8x12 synthetic font with half-transparent foregrounds; golden tolerance is max channel delta 4 (observed 1). Committed (LF) SHA-256: `crates/ascii-render/tests/export_pipeline.rs` `525b553e51279329fc2d9899daf2427012d6f550ee5e203c7e9db5068bb01a66`, `crates/ascii-render/src/png_export.rs` `d5d8f4a5d02df5a7a96cc4dd4c0a240c5e46e59d69b71205659a75b64a9c3c96`, `crates/ascii-render/src/renderer.rs` `43c2fa4e1e8ad2952dd4d3977518c054ea2850c9ec5bbee0ee64868890ec3b04`. The tests share a process-wide GPU lock because concurrent Vulkan device teardown crashed in one process. macOS/Linux runs are deferred by user decision; the `png_failures` lost-device case uses the host-reported `DeviceStatus`, not a physically removed adapter.

### Transactional export and receipts (VID-014, `ascii_render::commit`)

Implemented contract. `commit::export(&ExportRequest, &CancellationToken) -> Result<ExportReceipt, ExportFailure>` runs one `ExportProducer` (text/ANSI: `TextExportProducer`; PNG: `PngExportProducer`) into private staging beside the destination, validates the finished file with the target's own reader (`utf-8 grid reader`, `png decoder`) and only then publishes through a `Committer`. Admission is explicit: `ExportAdmission::try_admit` fails immediately with `Busy` when the concurrent-export limit is reached, and `max_output_bytes` bounds the staged artifact (`OutputTooLarge`).

- Failure behavior: cancellation, disk full or any producer I/O error, encoder/decode failure, validation failure, refused rename and a lost no-clobber race leave an existing destination byte-for-byte unchanged and remove owned staging files. The result is an `ExportFailure` (`Canceled` or `Failed`, `committed == false`, `existing_output_preserved`); there is no success receipt for partial output. Svg is permanently refused (`UnsupportedTarget`) until a separate safe outlined/raster design exists; unsupported targets never reach staging.
- Overwrite: `overwrite` is an explicit request field (CLI `--overwrite`, a confirmed UI choice); an existing destination without it fails before any work (`DestinationExists`) and again atomically at commit.
- Receipt (`ExportReceipt`): target path and kind, source/spec digest, output SHA-256 and length, font fingerprint, grid, algorithm identity, actual renderer/codec/backend identity, elapsed time, the validation reader and what it verified, `replaced_existing`, the platform commit guarantee, and disclosed limitations. `asciiwall convert --json` prints it as `receipt` for file outputs.
- Replacement guarantees: `LocalCommitter` stages with `tempfile` in the destination directory and publishes with the platform rename (Windows `MoveFileExW` replace/no-replace; POSIX `rename`/`link`), atomic only where the filesystem's rename is atomic (network, FAT-class and some overlay filesystems may differ); an unavailable no-clobber primitive fails closed. The CLI supplies `CliCommitter`, which publishes through `output::publish_file` (handle-relative owner-only staging on Windows, offline pinned output when `--offline`).
- Sequence producers (`ascii_render::media_targets`): `ClipExportProducer` streams an `AsciiFrameSequence` through `ClipWriter` into staging and validates with `ClipReader` (header, glyph table, every rational timestamp and every frame's cell digest); `VideoExportProducer` rasterizes each frame on the CPU, centers it on an optional canvas (opaque black padding or cropping, disclosed in the receipt), encodes GIF or APNG through `export_video` and validates by re-probing the staged file. Producers write to a seekable `ExportSink`; staging enforces the size limit by position, polls cancellation and rehashes the staged file before validation. Unsupported modes fail before any frame is rendered.
- CLI: `asciiwall bake` commits `.ascii-clip`, `.gif` and `.apng` output through this transaction with `CliCommitter` and prints the receipt under `result.receipt` (see the [command reference](../cli/command-reference.md)).
- Package producer (`ascii_render::PackageExportProducer`, `TargetKind::Package`): the transaction delegates `.asciiwall` output to the package crates instead of renaming a folder or video. `ascii_package::build_package` plans the dependency closure from the reviewed `PackageSource` (PKG-009: rights, license texts, private-setting redaction, size budget) and builds the deterministic `ascii-package-zip-v1` archive (PKG-010); the bytes are written in chunks into the transaction's staging file on the destination filesystem (size limit and cancellation apply); `ascii_package::verify_package_archive` then rehashes the staged file, reads its entry inventory back and runs the library import validator against a private library root beside the destination, removed afterwards. Only then does the transaction publish. The package receipt (entries, licenses, redacted keys) is available from `package_digest()` once validation passed. Exporter and importer therefore share one schema and one validator.
- CLI packages: `asciiwall package pack` and `package export` commit through this transaction with `CliCommitter` (pre-publication validation uses the same restricted resource worker as installs when it ships beside the CLI) and print the export receipt under `result.receipt` and the package receipt under `result.package`. `asciiwall bake --format package --package-descriptor <file>` first commits the baked clip through its own `ClipExportProducer` transaction into private staging, then packs it as `media/bake.ascii-clip` with the descriptor's identity, authors, license and license files; the JSON result adds `clip_receipt` (`outcome: "packaged"`) and `package`.
- Still manual: per-filesystem replacement evidence (network shares, FAT-class and overlay filesystems) needs a person's run on such a filesystem.

Verification: `cargo test -p ascii-render --test media_export` (package round trip through the importer, reproducible archives, a baked clip packaged rather than renamed, blocked plans, cancellation, size limit, no-clobber, failed validation keeping existing bytes, staging cleanup; byte-identical clips, reopen digests, staging cleanup on failure/cancellation, GIF/APNG decoded through the importer equal the CPU raster, canvas disclosure, capability failures commit nothing) and `cargo test -p asciiwall-cli --test engine_commands` on Windows 11 x64.

## Package export

Portable export embeds every required redistributable asset and attribution. It does not merely rename a project folder or a video. Relink/replace missing or restricted assets before packing. The package exporter and importer share the same schema and validation rules, and every export should pass a fresh import validation test.
