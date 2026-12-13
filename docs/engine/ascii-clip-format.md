# Precomputed ASCII clip format - draft version 1

This proposed internal portable character-animation format is separate from the outer `.asciiwall` ZIP package. Its suggested asset extension is `.ascii-clip`. The bounded portable reader accepts the uncompressed complete-frame v1 baseline; this document remains a draft and does not promise stable external compatibility.

## Purpose

Store timestamps and character grids without repeatedly decoding/converting the original raster video. Retain glyph identities and colors for compatible live effects. A clip does not retain the original source's spatial detail; a new sampling resolution still needs regeneration from source.

## Fixed header

All integers are little-endian; no native Rust layout is serialized. Header length is 64 bytes.

| Offset | Bytes | Field |
| --- | --- | --- |
| 0 | 8 | ASCII magic `ASCIICL1` |
| 8 | 2 | format version, 1 |
| 10 | 2 | flags, zero in v1 |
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

Each entry is 40 bytes: `pts_us:i64`, `duration_us:u64`, `payload_offset:u64`, `stored_length:u32`, `raw_length:u32`, `codec:u8`, `frame_kind:u8`, `reserved:u16`, `crc32:u32`. `codec=0` is uncompressed and mandatory; `codec=1` is zstd and requires the declared clip feature. `frame_kind=0` is a complete frame. Delta frames are not part of v1.

Each raw cell is 12 bytes: `glyph_index:u32`, four foreground RGBA bytes, four background RGBA bytes. `raw_length` must equal checked `columns * rows * 12`. CRC32 detects accidental corruption only; package/catalog hashes provide stronger integrity and are not author authentication by themselves.

## Validation

Require positive dimensions and durations, increasing presentation timestamps, valid glyph references, bounded frame/glyph counts, nonoverlapping header, glyph-table, index, and payload regions, and every offset/length inside the file. Reject integer overflow, unsupported flags/codecs/frame kinds, truncated data, invalid CRC-32, and index/payload overlap. Bound total decoded memory independently of input size.

An empty glyph table or frame index occupies no bytes and does not overlap another section, although its offset must still be in bounds and outside the header. A frame cannot reference an empty glyph table.

The portable reader currently accepts only `codec=0` complete frames with zero flags. The optional zstd codec is rejected until a clip feature declares and implements it. The reader caps one frame at 1,048,576 cells, the glyph table at 4096 entries, total frames at 65,536, and decoded frame payloads at 64 MiB. `parse_ascii_clip_with_limits` takes borrowed limits, including a clonable `DecodeResources` ledger that can be shared with image decodes and other clip parses. It atomically admits glyph, frame, cell and index scratch capacities before allocation, releases scratch on return, and retains the output charge until the clip is dropped. The default working and shared-memory limits are 128 MiB. Exact logical allocation capacities are charged; allocator metadata and physical overhead are excluded. Input is borrowed, not charged a second time, and is subject to a separate 128 MiB default length limit. Callers must account for their own input backing storage and reuse the same ledger across operations requiring an aggregate ceiling.

For uncompressed clips, the reader checks CRCs, region overlap and every frame's glyph references before allocating any decoded frame or cell vectors. Glyph-table and index scratch allocations still occur during validation, after whole-job admission.

The limits carry a shared `CancellationToken`. Cancellation is checked during glyph and index processing, CRC calculation, range sorting, glyph-reference validation and cell decoding, and before output publication. Checks occur at most 1024 CRC bytes or 128 cells/glyph entries apart; an individual allocator call is not interruptible. Cancellation drops partial storage and its reservations. A fresh token is required for a subsequent operation.

The hand-authored `clip_conformance` golden uses a 1×1 uncompressed frame and contains no external assets. Its SHA-256 and frame settings are recorded alongside its literal bytes. Its tests and the existing reader and glyph tests are conformance candidates, not evidence that the draft is stable; broader cross-platform test evidence remains outstanding.

## Seeking and export

Complete-frame indexing makes seeking straightforward and corruption isolation simpler than delta chains. This trades storage for implementation safety. Build a future delta extension only after measurements justify it. Export frame `i` at a rationally computed timestamp; avoid repeatedly adding a rounded duration and accumulating drift.

A 240x68 grid uses 195,840 raw bytes per frame; 30 FPS is about 5.88 MB/s before compression. This arithmetic is not a compression benchmark, and it explains why clips are not automatically smaller than ordinary video.
