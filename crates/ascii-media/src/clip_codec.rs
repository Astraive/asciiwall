//! Seekable, per-frame reader for ASCII clip v1 raw (`codec=0`) and optional zstd (`codec=1`) frames.
//!
//! [`ClipReader::open`] validates the header, glyph table and frame index once and retains only
//! that metadata. Payload bytes are checked lazily by [`ClipReader::read_frame`], which seeks
//! directly to a complete-frame index entry, so a corrupt frame never affects another frame.

use crate::clip::{ClipGlyphTableError, MAX_CLIP_GLYPH_COUNT, parse_clip_glyph_table_with_poll};
use crate::clip_reader::{
    CELL_LEN, ClipFrameError, ClipReadError, ClipReadLimits, FRAME_INDEX_ENTRY_LEN, HEADER_LEN,
    MAX_CELLS_PER_FRAME, MAX_DECODED_BYTES, MAX_FRAME_COUNT, ParsePhase, crc32, glyph_table_end,
    overlaps, sort_ranges, u16_at, u32_at, u64_at, usize_offset,
};
use crate::resources::{DecodeResources, MemoryPermit, exact_vec};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, GridSize, MalformedReason, UnsupportedReason, validate_grid_budget,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// Header flag bit declaring that the clip may contain `codec=1` (zstd) frames.
///
/// Readers built without the `clip-zstd` feature reject any clip that sets it.
pub const CLIP_FLAG_ZSTD: u16 = 1;

const CODEC_RAW: u8 = 0;
const CODEC_ZSTD: u8 = 1;

/// A clip frame read failure with its precise cause.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipReadFailure {
    /// The clip container or one frame payload is invalid, unsupported or over a local limit.
    Clip(ClipReadError),
    /// The caller's core frame budget or the core frame contract refused the frame.
    Core(Error),
}

impl std::fmt::Display for ClipReadFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Clip(error) => error.fmt(formatter),
            Self::Core(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ClipReadFailure {}

impl From<ClipReadError> for ClipReadFailure {
    fn from(error: ClipReadError) -> Self {
        Self::Clip(error)
    }
}

impl From<Error> for ClipReadFailure {
    fn from(error: Error) -> Self {
        Self::Core(error)
    }
}

impl From<ClipReadFailure> for Error {
    fn from(failure: ClipReadFailure) -> Self {
        match failure {
            ClipReadFailure::Core(error) => error,
            ClipReadFailure::Clip(error) => match error {
                ClipReadError::Cancelled => Self::Cancelled,
                ClipReadError::AllocationFailed => Self::AllocationFailed,
                ClipReadError::FrameIndexLengthOverflow => Self::SizeOverflow,
                ClipReadError::SharedBudgetExceeded
                | ClipReadError::WorkingLimitExceeded { .. }
                | ClipReadError::DecodedLimitExceeded { .. }
                | ClipReadError::InvalidFrame {
                    reason: ClipFrameError::ZstdWindowTooLarge { .. },
                    ..
                } => Self::BudgetExceeded(BudgetKind::RasterBytes),
                ClipReadError::InputLimitExceeded { .. }
                | ClipReadError::FrameCountLimitExceeded { .. } => {
                    Self::BudgetExceeded(BudgetKind::EncodedBytes)
                }
                ClipReadError::FrameOutOfRange { .. } => {
                    Self::Malformed(MalformedReason::InvalidConfiguration)
                }
                ClipReadError::UnsupportedVersion { .. }
                | ClipReadError::UnsupportedFlags { .. }
                | ClipReadError::InvalidFrame {
                    reason:
                        ClipFrameError::UnsupportedCodec { .. }
                        | ClipFrameError::UnsupportedFrameKind { .. }
                        | ClipFrameError::FeatureNotDeclared,
                    ..
                } => Self::Unsupported(UnsupportedReason::UnsupportedFormat),
                ClipReadError::InvalidFrame {
                    reason: ClipFrameError::GlyphIndexOutOfBounds { .. },
                    ..
                } => Self::Malformed(MalformedReason::GlyphIndexOutOfRange),
                _ => Self::Malformed(MalformedReason::InvalidEncodedData),
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct IndexEntry {
    pts_us: i64,
    duration_us: u64,
    payload: (usize, usize),
    codec: u8,
    crc32: u32,
}

/// A seekable reader over a borrowed ASCII clip v1 image.
///
/// The reader keeps only the validated header, glyph table and frame index. Each
/// [`Self::read_frame`] call independently seeks, checksums, decodes and validates one complete
/// frame into a fresh owned [`AsciiFrame`]; no buffer is shared between reads. Retained metadata
/// stays charged to the shared [`DecodeResources`] ledger until the reader is dropped; per-read
/// scratch is charged only for the duration of the call, and the returned frame's cell storage is
/// bounded by the caller's [`Budget`] but not retained in the ledger.
#[derive(Debug)]
pub struct ClipReader<'a> {
    bytes: &'a [u8],
    columns: u32,
    rows: u32,
    raw_length: usize,
    glyphs: Vec<char>,
    glyph_table_id: GlyphTableId,
    zstd_declared: bool,
    generation: u64,
    entries: Vec<IndexEntry>,
    resources: DecodeResources,
    cancellation: Arc<CancellationToken>,
    // Dropped after the allocations it charges.
    _memory_permit: MemoryPermit,
}

impl<'a> ClipReader<'a> {
    /// Validates the header, glyph table and frame index of `bytes` without touching payloads.
    ///
    /// `generation` is attached to every frame for stale-result rejection. Frame payload CRCs,
    /// decompression and glyph references are verified lazily in [`Self::read_frame`].
    pub fn open(
        bytes: &'a [u8],
        limits: &ClipReadLimits,
        generation: u64,
    ) -> Result<Self, ClipReadError> {
        let cancellation = Arc::clone(&limits.cancellation);
        let mut poll = |_: ParsePhase| {
            if cancellation.is_cancelled() {
                Err(ClipReadError::Cancelled)
            } else {
                Ok(())
            }
        };
        poll(ParsePhase::Header)?;
        let input_bytes =
            u64::try_from(bytes.len()).map_err(|_| ClipReadError::AllocationFailed)?;
        if input_bytes > limits.max_input_bytes {
            return Err(ClipReadError::InputLimitExceeded {
                bytes: input_bytes,
                maximum: limits.max_input_bytes,
            });
        }
        if bytes.len() < HEADER_LEN {
            return Err(ClipReadError::TruncatedHeader {
                available: bytes.len(),
            });
        }
        if &bytes[..8] != b"ASCIICL1" {
            return Err(ClipReadError::InvalidMagic);
        }
        let version = u16_at(bytes, 8);
        if version != 1 {
            return Err(ClipReadError::UnsupportedVersion { version });
        }
        let flags = u16_at(bytes, 10);
        let supported_flags = if cfg!(feature = "clip-zstd") {
            CLIP_FLAG_ZSTD
        } else {
            0
        };
        if flags & !supported_flags != 0 {
            return Err(ClipReadError::UnsupportedFlags { flags });
        }
        let zstd_declared = flags & CLIP_FLAG_ZSTD != 0;
        let header_length = u32_at(bytes, 12);
        if header_length != HEADER_LEN as u32 {
            return Err(ClipReadError::InvalidHeaderLength {
                length: header_length,
            });
        }
        let columns = u32_at(bytes, 16);
        let rows = u32_at(bytes, 20);
        if columns == 0 || rows == 0 {
            return Err(ClipReadError::InvalidDimensions { columns, rows });
        }
        let glyph_count = u32_at(bytes, 24);
        let (numerator, denominator) = (u32_at(bytes, 28), u32_at(bytes, 32));
        if numerator != 1 || denominator != 1_000_000 {
            return Err(ClipReadError::InvalidTimeBase {
                numerator,
                denominator,
            });
        }
        let frame_count = u64_at(bytes, 36);
        let max_frames = limits.max_frames.min(MAX_FRAME_COUNT);
        if frame_count > max_frames {
            return Err(ClipReadError::FrameCountLimitExceeded {
                count: frame_count,
                maximum: max_frames,
            });
        }
        let glyph_offset = usize_offset(u64_at(bytes, 44), "glyph table")?;
        let index_offset = usize_offset(u64_at(bytes, 52), "frame index")?;
        let reserved = u32_at(bytes, 60);
        if reserved != 0 {
            return Err(ClipReadError::InvalidReservedHeader { value: reserved });
        }
        if glyph_count > MAX_CLIP_GLYPH_COUNT {
            return Err(ClipReadError::InvalidGlyphTable(
                ClipGlyphTableError::GlyphCountLimitExceeded {
                    count: glyph_count,
                    maximum: MAX_CLIP_GLYPH_COUNT,
                },
            ));
        }
        let cell_count = u64::from(columns) * u64::from(rows);
        if cell_count > MAX_CELLS_PER_FRAME {
            return Err(ClipReadError::DecodedLimitExceeded {
                bytes: cell_count.saturating_mul(CELL_LEN as u64),
                maximum: MAX_CELLS_PER_FRAME * CELL_LEN as u64,
            });
        }
        let raw_length = cell_count * CELL_LEN as u64;
        let max_raw = limits.max_decoded_bytes.min(MAX_DECODED_BYTES);
        if raw_length > max_raw {
            return Err(ClipReadError::DecodedLimitExceeded {
                bytes: raw_length,
                maximum: max_raw,
            });
        }
        let index_length = frame_count
            .checked_mul(FRAME_INDEX_ENTRY_LEN as u64)
            .ok_or(ClipReadError::FrameIndexLengthOverflow)?;
        let index_end = usize::try_from(index_length)
            .ok()
            .and_then(|length| index_offset.checked_add(length))
            .ok_or(ClipReadError::FrameIndexLengthOverflow)?;
        if index_offset < HEADER_LEN {
            return Err(ClipReadError::InvalidOffset {
                section: "frame index",
                offset: index_offset as u64,
            });
        }
        if index_end > bytes.len() {
            return Err(ClipReadError::TruncatedSection {
                section: "frame index",
                offset: index_offset as u64,
                length: index_length,
            });
        }
        let table_end = glyph_table_end(bytes, glyph_offset, glyph_count, &mut poll)?;
        let header_range = (0usize, HEADER_LEN);
        let table_range = (glyph_offset, table_end);
        let index_range = (index_offset, index_end);
        for (first, second, first_name, second_name) in [
            (header_range, table_range, "header", "glyph table"),
            (header_range, index_range, "header", "frame index"),
            (table_range, index_range, "glyph table", "frame index"),
        ] {
            if overlaps(first, second) {
                return Err(ClipReadError::OverlappingSections {
                    first: first_name,
                    second: second_name,
                });
            }
        }

        let entry_size = std::mem::size_of::<IndexEntry>() as u64;
        let range_size = std::mem::size_of::<(usize, usize)>() as u64;
        let retained_bytes = frame_count
            .checked_mul(entry_size)
            .and_then(|n| {
                n.checked_add(u64::from(glyph_count) * std::mem::size_of::<char>() as u64)
            })
            .ok_or(ClipReadError::FrameIndexLengthOverflow)?;
        let working_bytes = frame_count
            .checked_mul(range_size)
            .and_then(|n| n.checked_add(retained_bytes))
            .ok_or(ClipReadError::FrameIndexLengthOverflow)?;
        if working_bytes > limits.max_working_bytes {
            return Err(ClipReadError::WorkingLimitExceeded {
                bytes: working_bytes,
                maximum: limits.max_working_bytes,
            });
        }
        let mut scratch_permit = limits
            .resources
            .try_reserve_memory(working_bytes)
            .map_err(|_| ClipReadError::SharedBudgetExceeded)?;
        let retained_permit = scratch_permit.split(retained_bytes);

        let table = parse_clip_glyph_table_with_poll(
            &bytes[glyph_offset..table_end],
            glyph_count,
            &mut || poll(ParsePhase::Glyph).map_err(|_| ClipGlyphTableError::Cancelled),
        )
        .map_err(|error| match error {
            ClipGlyphTableError::Cancelled => ClipReadError::Cancelled,
            other => ClipReadError::InvalidGlyphTable(other),
        })?;
        let glyphs = {
            let mut glyphs =
                exact_vec(table.glyphs().len()).map_err(|_| ClipReadError::AllocationFailed)?;
            glyphs.extend_from_slice(table.glyphs());
            glyphs
        };

        let frame_capacity =
            usize::try_from(frame_count).map_err(|_| ClipReadError::AllocationFailed)?;
        let mut entries = exact_vec(frame_capacity).map_err(|_| ClipReadError::AllocationFailed)?;
        let mut ranges = exact_vec(frame_capacity).map_err(|_| ClipReadError::AllocationFailed)?;
        let max_stored = raw_length + raw_length / 128 + 1024;
        let mut previous_pts = None;
        for index in 0..frame_count {
            poll(ParsePhase::Index)?;
            let start = index_offset + index as usize * FRAME_INDEX_ENTRY_LEN;
            let entry = &bytes[start..start + FRAME_INDEX_ENTRY_LEN];
            let pts_us = i64::from_le_bytes(entry[0..8].try_into().expect("fixed-size field"));
            let duration_us = u64_at(entry, 8);
            let payload_offset = u64_at(entry, 16);
            let stored_length = u32_at(entry, 24);
            let declared_raw = u32_at(entry, 28);
            let (codec, frame_kind) = (entry[32], entry[33]);
            let entry_reserved = u16_at(entry, 34);
            let crc = u32_at(entry, 36);
            let invalid = |reason| ClipReadError::InvalidFrame { index, reason };
            if duration_us == 0 {
                return Err(invalid(ClipFrameError::ZeroDuration));
            }
            if previous_pts.is_some_and(|previous| pts_us <= previous) {
                return Err(invalid(ClipFrameError::NonIncreasingTimestamp));
            }
            previous_pts = Some(pts_us);
            if entry_reserved != 0 {
                return Err(invalid(ClipFrameError::InvalidReserved));
            }
            match codec {
                CODEC_RAW => {}
                CODEC_ZSTD if zstd_declared => {}
                CODEC_ZSTD => return Err(invalid(ClipFrameError::FeatureNotDeclared)),
                other => return Err(invalid(ClipFrameError::UnsupportedCodec { codec: other })),
            }
            if frame_kind != 0 {
                return Err(invalid(ClipFrameError::UnsupportedFrameKind {
                    kind: frame_kind,
                }));
            }
            if u64::from(declared_raw) != raw_length {
                return Err(invalid(ClipFrameError::RawLengthMismatch {
                    declared: declared_raw,
                    expected: raw_length,
                }));
            }
            let expected_stored =
                u32::try_from(raw_length).map_err(|_| ClipReadError::FrameIndexLengthOverflow)?;
            if codec == CODEC_RAW && stored_length != expected_stored {
                return Err(invalid(ClipFrameError::StoredLengthMismatch {
                    declared: stored_length,
                    expected: expected_stored,
                }));
            }
            if codec == CODEC_ZSTD && (stored_length == 0 || u64::from(stored_length) > max_stored)
            {
                return Err(invalid(ClipFrameError::StoredLengthMismatch {
                    declared: stored_length,
                    expected: u32::try_from(max_stored).unwrap_or(u32::MAX),
                }));
            }
            let payload_start = usize::try_from(payload_offset)
                .map_err(|_| invalid(ClipFrameError::PayloadOutOfBounds))?;
            let payload_end = payload_start
                .checked_add(stored_length as usize)
                .filter(|end| *end <= bytes.len())
                .ok_or_else(|| invalid(ClipFrameError::PayloadOutOfBounds))?;
            let payload = (payload_start, payload_end);
            if overlaps(payload, header_range)
                || overlaps(payload, table_range)
                || overlaps(payload, index_range)
            {
                return Err(invalid(ClipFrameError::PayloadOverlap));
            }
            ranges.push(payload);
            entries.push(IndexEntry {
                pts_us,
                duration_us,
                payload,
                codec,
                crc32: crc,
            });
        }
        sort_ranges(&mut ranges, &mut poll)?;
        for (position, pair) in ranges.windows(2).enumerate() {
            if position % 128 == 0 {
                poll(ParsePhase::Sort)?;
            }
            if pair[0].1 > pair[1].0 {
                return Err(ClipReadError::OverlappingSections {
                    first: "frame payload",
                    second: "another frame payload",
                });
            }
        }
        drop(ranges);
        drop(scratch_permit);
        poll(ParsePhase::Publish)?;

        let glyph_table_id = glyph_table_identity(&glyphs);
        Ok(Self {
            bytes,
            columns,
            rows,
            raw_length: raw_length as usize,
            glyphs,
            glyph_table_id,
            zstd_declared,
            generation,
            entries,
            resources: limits.resources.clone(),
            cancellation,
            _memory_permit: retained_permit,
        })
    }

    /// Returns the number of complete frames in the clip.
    #[must_use]
    pub fn frame_count(&self) -> u64 {
        self.entries.len() as u64
    }

    /// Returns the clip grid size.
    #[must_use]
    pub const fn grid_size(&self) -> GridSize {
        GridSize::new(self.columns, self.rows)
    }

    /// Returns the glyph table in serialized order.
    #[must_use]
    pub fn glyphs(&self) -> &[char] {
        &self.glyphs
    }

    /// Returns the identity bound to every frame read from this clip.
    ///
    /// It is the SHA-256 of `"ascii-clip-glyph-table-v1"`, the glyph count as little-endian
    /// `u32`, then each glyph's scalar value as little-endian `u32` in table order.
    #[must_use]
    pub const fn glyph_table_id(&self) -> GlyphTableId {
        self.glyph_table_id
    }

    /// Returns whether the header declares the optional zstd codec.
    #[must_use]
    pub const fn zstd_declared(&self) -> bool {
        self.zstd_declared
    }

    /// Reads one complete frame, mapping failures to the shared core error type.
    ///
    /// See [`Self::read_frame_detailed`] for the precise cause.
    pub fn read_frame(&mut self, index: u64, budget: &Budget) -> Result<AsciiFrame, Error> {
        self.read_frame_detailed(index, budget).map_err(Error::from)
    }

    /// Seeks to frame `index`, verifies its CRC-32, decodes it and validates it as a core frame.
    ///
    /// Nothing is published unless the stored length, CRC-32, decoded length, every glyph index
    /// and the caller's remaining `budget` are all satisfied. Failure leaves the reader usable for
    /// any other frame; only cancellation is sticky because the token is shared with the job.
    pub fn read_frame_detailed(
        &mut self,
        index: u64,
        budget: &Budget,
    ) -> Result<AsciiFrame, ClipReadFailure> {
        let poll = |phase: ParsePhase| {
            let _ = phase;
            if self.cancellation.is_cancelled() {
                Err(ClipReadError::Cancelled)
            } else {
                Ok(())
            }
        };
        poll(ParsePhase::Header)?;
        let entry = usize::try_from(index)
            .ok()
            .and_then(|position| self.entries.get(position))
            .copied()
            .ok_or(ClipReadError::FrameOutOfRange {
                index,
                count: self.entries.len() as u64,
            })?;
        let invalid = |reason| ClipReadError::InvalidFrame { index, reason };

        // Refuse over-budget frames before reading or allocating anything for them.
        let grid = validate_grid_budget(self.grid_size(), budget, &self.cancellation)?;
        let raw_length = self.raw_length;
        let payload = &self.bytes[entry.payload.0..entry.payload.1];

        let mut scratch = grid.frame_bytes();
        let zstd_window = max_zstd_window(raw_length);
        if entry.codec == CODEC_ZSTD {
            // Reserve the largest window the decoder will accept before it allocates one.
            scratch = scratch
                .checked_add(raw_length as u64)
                .and_then(|n| n.checked_add(zstd_window))
                .ok_or(ClipReadError::FrameIndexLengthOverflow)?;
        }
        let _scratch_permit = self
            .resources
            .try_reserve_memory(scratch)
            .map_err(|_| ClipReadError::SharedBudgetExceeded)?;

        let actual_crc = crc32(payload, &mut |phase| poll(phase))?;
        if actual_crc != entry.crc32 {
            return Err(invalid(ClipFrameError::ChecksumMismatch {
                expected: entry.crc32,
                actual: actual_crc,
            })
            .into());
        }

        let decompressed;
        let raw: &[u8] = if entry.codec == CODEC_RAW {
            payload
        } else {
            decompressed = decompress_zstd(payload, raw_length, zstd_window, index, &poll)?;
            &decompressed
        };
        if raw.len() != raw_length {
            return Err(invalid(ClipFrameError::DecompressedLengthMismatch {
                expected: raw_length as u32,
                actual: raw.len() as u64,
            })
            .into());
        }

        let mut cells: Vec<AsciiCell> =
            exact_vec(grid.cell_count_usize()).map_err(|_| ClipReadError::AllocationFailed)?;
        let glyph_count = self.glyphs.len();
        for (cell, chunk) in raw.as_chunks::<CELL_LEN>().0.iter().enumerate() {
            if cell % 128 == 0 {
                poll(ParsePhase::Decode)?;
            }
            let glyph = u32::from_le_bytes(chunk[0..4].try_into().expect("fixed-size field"));
            if glyph as usize >= glyph_count {
                return Err(invalid(ClipFrameError::GlyphIndexOutOfBounds {
                    cell: cell as u64,
                    glyph_index: glyph,
                })
                .into());
            }
            cells.push(AsciiCell::new(
                glyph,
                [chunk[4], chunk[5], chunk[6], chunk[7]],
                [chunk[8], chunk[9], chunk[10], chunk[11]],
            ));
        }
        poll(ParsePhase::Publish)?;
        let metadata = FrameMetadata::new(
            self.glyph_table_id,
            index,
            self.generation,
            entry.pts_us,
            entry.duration_us,
        );
        let glyph_count =
            u32::try_from(glyph_count).map_err(|_| ClipReadError::AllocationFailed)?;
        let frame = AsciiFrame::try_new(
            self.grid_size(),
            metadata,
            cells,
            glyph_count,
            budget,
            &self.cancellation,
        )?;
        self.cancellation
            .commit_if_not_cancelled(|| frame)
            .map_err(ClipReadFailure::Core)
    }
}

pub(crate) fn glyph_table_identity(glyphs: &[char]) -> GlyphTableId {
    let mut hasher = Sha256::new();
    hasher.update(b"ascii-clip-glyph-table-v1");
    hasher.update((glyphs.len() as u32).to_le_bytes());
    for glyph in glyphs {
        hasher.update((*glyph as u32).to_le_bytes());
    }
    GlyphTableId::new(hasher.finalize().into())
}

/// Upper bound on a zstd window for a frame with `raw_length` decoded bytes: twice the raw length
/// with a 1 MiB floor, independent of the stored length. The bound is charged to the shared
/// ledger before the decoder allocates its window.
fn max_zstd_window(raw_length: usize) -> u64 {
    (raw_length as u64).saturating_mul(2).max(1 << 20)
}

#[cfg(feature = "clip-zstd")]
fn decompress_zstd(
    payload: &[u8],
    raw_length: usize,
    window: u64,
    index: u64,
    poll: &impl Fn(ParsePhase) -> Result<(), ClipReadError>,
) -> Result<Vec<u8>, ClipReadError> {
    use ruzstd::io::Read;
    let invalid = |reason| ClipReadError::InvalidFrame { index, reason };
    let mut output: Vec<u8> = exact_vec(raw_length).map_err(|_| ClipReadError::AllocationFailed)?;
    let mut decoder = ruzstd::decoding::StreamingDecoder::new_with_max_window_size(payload, window)
        .map_err(|error| match error {
            ruzstd::decoding::errors::FrameDecoderError::WindowSizeTooBig { requested, max } => {
                invalid(ClipFrameError::ZstdWindowTooLarge {
                    window: requested,
                    maximum: max,
                })
            }
            _ => invalid(ClipFrameError::ZstdInvalid),
        })?;
    // Zero means the frame omits its content size (or declares an impossible empty frame); the
    // exact decoded length is still enforced below.
    let declared = decoder.decoder.content_size();
    if declared != 0 && declared != raw_length as u64 {
        return Err(invalid(ClipFrameError::DecompressedLengthMismatch {
            expected: raw_length as u32,
            actual: declared,
        }));
    }
    let mut chunk = [0u8; 4096];
    loop {
        poll(ParsePhase::Decode)?;
        let read = decoder
            .read(&mut chunk)
            .map_err(|_| invalid(ClipFrameError::ZstdInvalid))?;
        if read == 0 {
            break;
        }
        if output.len() + read > raw_length {
            return Err(invalid(ClipFrameError::DecompressionOverrun {
                expected: raw_length as u32,
            }));
        }
        output.extend_from_slice(&chunk[..read]);
    }
    if !decoder.into_inner().is_empty() {
        return Err(invalid(ClipFrameError::TrailingPayloadBytes));
    }
    Ok(output)
}

#[cfg(not(feature = "clip-zstd"))]
fn decompress_zstd(
    _: &[u8],
    _: usize,
    _: u64,
    index: u64,
    _: &impl Fn(ParsePhase) -> Result<(), ClipReadError>,
) -> Result<Vec<u8>, ClipReadError> {
    Err(ClipReadError::InvalidFrame {
        index,
        reason: ClipFrameError::FeatureNotDeclared,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_iso_hdlc_check_value() {
        // CRC-32/ISO-HDLC (IEEE 802.3): reflected polynomial 0xEDB88320, init and xor-out
        // 0xFFFFFFFF. The catalogue check value for "123456789" is 0xCBF43926.
        assert_eq!(crc32(b"123456789", &mut |_| Ok(())).unwrap(), 0xCBF4_3926);
        assert_eq!(crc32(b"", &mut |_| Ok(())).unwrap(), 0);
    }
}
