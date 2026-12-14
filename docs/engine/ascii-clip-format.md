# Precomputed ASCII clip format - draft version 1

This proposed internal portable character-animation format is separate from the outer `.asciiwall` ZIP package. Its suggested asset extension is `.ascii-clip`. The bounded portable reader accepts the uncompressed complete-frame v1 baseline and a deterministic writer produces it; this document remains a draft and does not promise stable external compatibility.

## Purpose

Store timestamps and character grids without repeatedly decoding/converting the original raster video. Retain glyph identities and colors for compatible live effects. A clip does not retain the original source's spatial detail; a new sampling resolution still needs regeneration from source.

## Fixed header

All integers are little-endian; no native Rust layout is serialized. Header length is 64 bytes.

| Offset | Bytes | Field |
| --- | --- | --- |
| 0 | 8 | ASCII magic `ASCIICL1` |
| 8 | 2 | format version, 1 |
| 10 | 2 | flags: bit 0 (`0x0001`) declares optional `codec=1` zstd frames; all other bits zero in v1 |
| 12 | 4 | header length, 64 |
| 16 | 4 | columns |
| 20 | 4 | rows |
| 24 | 4 | glyph count |
| 28 | 4 | time-base numerator, 1 |
| 32 | 4 | time-base denominator, 1000000 |
| 36 | 8 | frame count |
| 44 | 8 | glyph-table offset |
| 52 | 8 | frame-index offset |
| 60 | 4 | reserved, zero |

Glyph-table entries are `u16 byte_length` followed by UTF-8 bytes. Version one accepts only supported single-cell glyphs, length 1-32 bytes, with no control sequences. The table must contain exactly the declared count. Font identity and license information remain in the enclosing package manifest/settings.

## Frame index

Each entry is 40 bytes: `pts_us:i64`, `duration_us:u64`, `payload_offset:u64`, `stored_length:u32`, `raw_length:u32`, `codec:u8`, `frame_kind:u8`, `reserved:u16`, `crc32:u32`. `codec=0` is uncompressed and mandatory; `codec=1` is zstd and requires the clip to declare it in header flag bit 0 and the reader build to enable the `clip-zstd` feature. `frame_kind=0` is a complete frame. Delta frames are not part of v1.

Each raw cell is 12 bytes: `glyph_index:u32`, four foreground RGBA bytes, four background RGBA bytes. `raw_length` must equal checked `columns * rows * 12`. The CRC is CRC-32/ISO-HDLC (IEEE 802.3: reflected polynomial `0xEDB88320`, initial value and final XOR `0xFFFFFFFF`; check value `0xCBF43926` for ASCII `123456789`) computed over the *stored* payload bytes, so for `codec=1` it covers the compressed bytes and the decoded length is checked separately. CRC32 detects accidental corruption only; package/catalog hashes provide stronger integrity and are not author authentication by themselves.

## Validation

Require positive dimensions and durations, increasing presentation timestamps, valid glyph references, bounded frame/glyph counts, nonoverlapping header, glyph-table, index, and payload regions, and every offset/length inside the file. Reject integer overflow, unsupported flags/codecs/frame kinds, truncated data, invalid CRC-32, and index/payload overlap. Bound total decoded memory independently of input size.

An empty glyph table or frame index occupies no bytes and does not overlap another section, although its offset must still be in bounds and outside the header. A frame cannot reference an empty glyph table.

The whole-clip parser `parse_ascii_clip` accepts only `codec=0` complete frames with zero flags and rejects zstd; the seekable `ClipReader` below additionally accepts `codec=1` when the build enables `clip-zstd` and the clip declares it. The reader caps one frame at 1,048,576 cells, the glyph table at 4096 entries, total frames at 65,536, and decoded frame payloads at 64 MiB. `parse_ascii_clip_with_limits` takes borrowed limits, including a clonable `DecodeResources` ledger that can be shared with image decodes and other clip parses. It atomically admits glyph, frame, cell and index scratch capacities before allocation, releases scratch on return, and retains the output charge until the clip is dropped. The default working and shared-memory limits are 128 MiB. Exact logical allocation capacities are charged; allocator metadata and physical overhead are excluded. Input is borrowed, not charged a second time, and is subject to a separate 128 MiB default length limit. Callers must account for their own input backing storage and reuse the same ledger across operations requiring an aggregate ceiling.

For uncompressed clips, the reader checks CRCs, region overlap and every frame's glyph references before allocating any decoded frame or cell vectors. Glyph-table and index scratch allocations still occur during validation, after whole-job admission.

The limits carry a shared `CancellationToken`. Cancellation is checked during glyph and index processing, CRC calculation, range sorting, glyph-reference validation and cell decoding, and before output publication. Checks occur at most 1024 CRC bytes or 128 cells/glyph entries apart; an individual allocator call is not interruptible. Cancellation drops partial storage and its reservations. A fresh token is required for a subsequent operation.

The hand-authored `clip_conformance` golden uses a 1×1 uncompressed frame and contains no external assets. Its SHA-256 and frame settings are recorded alongside its literal bytes. Its tests and the existing reader and glyph tests are conformance candidates, not evidence that the draft is stable; broader cross-platform test evidence remains outstanding.

## Seekable frame reader

`ClipReader::open(bytes, &ClipReadLimits, generation)` validates the header, glyph table and frame index (offsets, region overlap, timestamps, codecs, lengths) once and retains only that metadata, charged to the shared `DecodeResources` ledger until the reader is dropped. It does not read payloads. `ClipReader::read_frame(&mut self, index, &Budget) -> Result<AsciiFrame, Error>` (and `read_frame_detailed`, which returns the precise `ClipReadFailure`) then seeks directly to that complete-frame index entry, so no earlier frame is decoded, and each call decodes into fresh storage: nothing is shared between reads. A frame that fails its CRC, decode or glyph validation returns an error and leaves every other frame readable. Cancellation is sticky because the token is shared with the job.

Per read, the order is: the caller's core `Budget` (frame bytes and work units) is checked from the grid before any allocation; scratch (the cell vector, plus the raw buffer and zstd window for `codec=1`) is reserved on the whole-job ledger and released on return; the stored payload CRC-32 is verified; `codec=1` payloads are decompressed into a buffer bounded to exactly `raw_length` bytes; every glyph index is checked against the glyph table; and `AsciiFrame::try_new` revalidates the result before it is published. The returned frame's cell storage is bounded by the caller's `Budget` but is not retained on the ledger. Over-budget frames fail with `BudgetExceeded` before any frame storage is allocated.

Zstd (`codec=1`) is decoded with the pure-Rust `ruzstd` crate behind the optional `clip-zstd` feature. Without the feature the reader rejects any header declaring bit 0 (`UnsupportedFlags`); a `codec=1` entry in a clip that does not declare the bit is rejected (`FeatureNotDeclared`); codecs above 1 and every non-zero `frame_kind` (v1 has no delta frames) are rejected. Decompression is bounded independently of stored size: the stored length of a zstd payload may not exceed `raw_length + raw_length / 128 + 1024`, the zstd window may not exceed `max(2 * raw_length, 1 MiB)` (checked before the decoder allocates and charged to the ledger), a declared zstd content size must equal `raw_length`, the decoded stream must be exactly `raw_length` bytes (overrun and short output are distinct errors), dictionaries are not supported, and bytes after the end of the zstd frame are rejected.

Frames carry the reader's `generation`, `frame_id` equal to the frame index, the index entry's `pts_us` and `duration_us`, and a `GlyphTableId` equal to SHA-256 over `"ascii-clip-glyph-table-v1"`, the glyph count as little-endian `u32`, and each glyph's scalar value as little-endian `u32` in table order. Reordering glyphs therefore changes the identity.

Evidence: `cargo test -p ascii-media --test clip_codec` (golden raw and zstd frames with exact glyphs/colors/PTS/duration, corruption isolation, bomb and length-lie cases, budget and cancellation refusal, and exhaustive single-bit and truncation sweeps) on Windows 11 x64; fixtures are generated in-process from literal cell values. `fuzz/fuzz_targets/clip_reader.rs` with seed corpus `fuzz/corpus/clip_reader` (regenerate with the ignored `write_fuzz_seed_corpus` test) is provided for `cargo fuzz run clip_reader`; it requires a nightly toolchain with libFuzzer, which this environment lacks, so no fuzz-run evidence is recorded and the bit-flip sweep is the substitute. Seed SHA-256: `raw-2x2-two-frames` 9646a50d0e7a4ee741e84f6fda3fcfef72fd85c9ac5ee6907702fdc8892d9334, `zstd-2x2-two-frames` d793c4027de490c3ec0c14286113458b297879caa9d565ae399ce7fdfe300356, `mixed-2x2` 0b08700e39c19061ab29e81a5943eff2d01efc5b9ae3c380f34ca199ab6bba9f. macOS and Linux runs are deferred.

## Clip writer

`ClipWriter` (`crates/ascii-media/src/clip_writer.rs`) emits this exact draft v1 layout: the 64-byte header, the glyph table, the 40-byte frame index, then complete-frame payloads, all little-endian with zero reserved fields, `frame_kind` and (for `codec=0`) flags. `ClipWriter::new(sink, ClipWriterConfig)` takes a `Write + Read + Seek` sink, an exact declared frame count, the glyph table, a rational `ClipFrameRate`, the codec and `ClipWriteLimits` (shared `DecodeResources` ledger, working-byte cap, cancellation token). It writes the header, glyph table and a zeroed index region; `push_frame`/`push_cells` stream one frame at a time through a single reusable raw buffer (plus a bounded zstd buffer for `codec=1`), so a whole uncompressed clip is never held in memory; `finish` writes the index and reads the image back.

- Codecs: `ClipWriteCodec::Raw` (`codec=0`, stored length = raw length) is the baseline. `Zstd` (`codec=1`) needs the `clip-zstd` feature (otherwise `ZstdNotAvailable`), sets header flag bit 0, and rejects a payload above the reader's stored-length bound `raw + raw/128 + 1024`. Every index entry records exact stored and raw sizes and the CRC-32/ISO-HDLC of the *stored* bytes, matching the reader.
- Timing: frame `i` has `pts_us = round_half_up(i * 1_000_000 * denominator / numerator)` computed independently for each `i` in 128-bit checked arithmetic (never by adding a rounded duration, so there is no cumulative drift). The duration of frame `i` is `pts_us(i + 1) - pts_us(i)`; the final frame therefore ends at `pts_us(frame_count)`. A zero numerator or denominator, a duration that rounds to zero (rates above about 1,000,000 fps), a timestamp beyond `i64` microseconds, or more than 65,536 frames is rejected before any byte is written. Timestamps are positive-duration and strictly increasing by construction.
- Validation: dimensions, glyph repertoire (4096 entries, supported single-cell scalars), frame shape and every cell's glyph index are checked before a frame's bytes are written; a refused frame writes nothing. Pushing more or fewer frames than declared is an error.
- Verification and receipt: `finish` re-reads the header, glyph table, index and every payload CRC from the sink and checks the final length; only then does it return a `ClipWriteReceipt` (length, SHA-256, glyph table identity, glyphs, optional caller font identity, grid, codec). `ClipWriteReceipt::verify_with_reader` opens the finalized bytes with a fresh `ClipReader`, reads every frame and checks the timestamps against the rational reference. Cancellation, a short write that makes no progress, a full disk or an invalid glyph yields an error and no receipt, poisons the writer for I/O failures, and releases every reservation on drop. Destination transactions and overwrite policy are the caller's (VID-014); this module only serializes and validates.
- Identity: the clip stores only glyph scalars; the receipt retains the glyph table identity and the caller's font identity string for the enclosing package manifest. Font licenses stay in package metadata and the header is not extended. Changing the sampling resolution (columns/rows) requires regenerating the clip from the raster source.
- Storage arithmetic (not a measurement): 240x68 cells x 12 bytes = 195,840 raw bytes per frame, about 5.88 MB/s at 30 FPS before compression. No compression ratio is claimed, and a clip is not guaranteed to be smaller than the source video.

Evidence: `cargo test -p ascii-media --test clip_codec writer_golden`, `rational_writer` and `writer_failures` on Windows 11 x64. The golden compares the 2x2 two-frame raw and zstd output byte for byte with the independent in-test builder and literal header and index bytes; the rational test checks all 65,536 timestamps of a 30000/1001 clip against exact integer arithmetic; the failure test covers invalid glyph, disk full, zero-progress writes, cancellation, budget refusal and reservation release. Fixtures are generated in-process from literal cell values (no assets, no network). macOS and Linux runs are deferred by user decision.

## Seeking and export

Complete-frame indexing makes seeking straightforward and corruption isolation simpler than delta chains. This trades storage for implementation safety. Build a future delta extension only after measurements justify it. Export frame `i` at a rationally computed timestamp; avoid repeatedly adding a rounded duration and accumulating drift.

A 240x68 grid uses 195,840 raw bytes per frame; 30 FPS is about 5.88 MB/s before compression. This arithmetic is not a compression benchmark, and it explains why clips are not automatically smaller than ordinary video.
