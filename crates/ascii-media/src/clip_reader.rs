//! Bounded reader for the draft ASCII clip v1 container.
use crate::clip::{
    ClipGlyphTable, ClipGlyphTableError, MAX_CLIP_GLYPH_COUNT, parse_clip_glyph_table_with_poll,
};
use crate::resources::{DecodeResources, MemoryPermit, exact_vec};
use ascii_core::CancellationToken;
use std::fmt;
use std::sync::Arc;

pub(crate) const HEADER_LEN: usize = 64;
pub(crate) const FRAME_INDEX_ENTRY_LEN: usize = 40;
pub(crate) const CELL_LEN: usize = 12;
pub(crate) const MAX_CELLS_PER_FRAME: u64 = 1_048_576;
pub(crate) const MAX_FRAME_COUNT: u64 = 65_536;
pub(crate) const MAX_DECODED_BYTES: u64 = 64 * 1024 * 1024;

/// Per-call limits and shared retained-storage ledger for clip parsing.
///
/// Input remains borrowed and separately owned. Allocator metadata and physical
/// allocator overhead are not included in the logical capacity ledger.
#[derive(Clone, Debug)]
pub struct ClipReadLimits {
    /// Maximum accepted frame count, also subject to the format reader ceiling.
    pub max_frames: u64,
    /// Maximum requested bytes for decoded cells.
    pub max_decoded_bytes: u64,
    /// Maximum combined requested bytes for cells, glyphs, frames and parser scratch.
    pub max_working_bytes: u64,
    /// Maximum borrowed input length; the input itself is not charged to this ledger.
    pub max_input_bytes: u64,
    /// Share this ledger with other clip parses and image decodes in the same job.
    pub resources: DecodeResources,
    /// Cancellation may be requested from another thread while parsing.
    pub cancellation: Arc<CancellationToken>,
}

impl Default for ClipReadLimits {
    fn default() -> Self {
        Self {
            max_frames: MAX_FRAME_COUNT,
            max_decoded_bytes: MAX_DECODED_BYTES,
            max_working_bytes: 128 * 1024 * 1024,
            max_input_bytes: 128 * 1024 * 1024,
            resources: DecodeResources::new(u32::MAX, 128 * 1024 * 1024),
            cancellation: Arc::new(CancellationToken::new()),
        }
    }
}

/// A decoded ASCII clip v1 with validated glyph identities and complete frames.
#[derive(Debug)]
pub struct AsciiClip {
    columns: u32,
    rows: u32,
    glyphs: ClipGlyphTable,
    frames: Vec<ClipFrame>,
    // Dropped after the allocations it charges.
    _memory_permit: MemoryPermit,
}

impl PartialEq for AsciiClip {
    fn eq(&self, other: &Self) -> bool {
        self.columns == other.columns
            && self.rows == other.rows
            && self.glyphs == other.glyphs
            && self.frames == other.frames
    }
}

impl Eq for AsciiClip {}

impl AsciiClip {
    /// Returns the number of columns in each frame.
    #[must_use]
    pub const fn columns(&self) -> u32 {
        self.columns
    }

    /// Returns the number of rows in each frame.
    #[must_use]
    pub const fn rows(&self) -> u32 {
        self.rows
    }

    /// Returns the supported glyphs in serialized table order.
    #[must_use]
    pub fn glyphs(&self) -> &[char] {
        self.glyphs.glyphs()
    }

    /// Returns decoded complete frames in presentation order.
    #[must_use]
    pub fn frames(&self) -> &[ClipFrame] {
        &self.frames
    }
}

/// A decoded, validated complete clip frame.
#[derive(Debug, Eq, PartialEq)]
pub struct ClipFrame {
    pts_us: i64,
    duration_us: u64,
    cells: Vec<ClipCell>,
}

impl ClipFrame {
    /// Returns this frame's presentation timestamp in microseconds.
    #[must_use]
    pub const fn pts_us(&self) -> i64 {
        self.pts_us
    }

    /// Returns this frame's duration in microseconds.
    #[must_use]
    pub const fn duration_us(&self) -> u64 {
        self.duration_us
    }

    /// Returns cells in row-major order.
    #[must_use]
    pub fn cells(&self) -> &[ClipCell] {
        &self.cells
    }
}

/// A clip cell referencing the validated glyph table and carrying RGBA colors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClipCell {
    glyph_index: u32,
    foreground: [u8; 4],
    background: [u8; 4],
}

impl ClipCell {
    /// Returns this cell's index into [`AsciiClip::glyphs`].
    #[must_use]
    pub const fn glyph_index(self) -> u32 {
        self.glyph_index
    }

    /// Returns this cell's foreground RGBA value.
    #[must_use]
    pub const fn foreground(self) -> [u8; 4] {
        self.foreground
    }

    /// Returns this cell's background RGBA value.
    #[must_use]
    pub const fn background(self) -> [u8; 4] {
        self.background
    }
}

/// A malformed, unsupported, or over-budget ASCII clip v1 payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipReadError {
    TruncatedHeader {
        available: usize,
    },
    InvalidMagic,
    UnsupportedVersion {
        version: u16,
    },
    UnsupportedFlags {
        flags: u16,
    },
    InvalidHeaderLength {
        length: u32,
    },
    InvalidDimensions {
        columns: u32,
        rows: u32,
    },
    InvalidTimeBase {
        numerator: u32,
        denominator: u32,
    },
    InvalidReservedHeader {
        value: u32,
    },
    FrameCountLimitExceeded {
        count: u64,
        maximum: u64,
    },
    InvalidOffset {
        section: &'static str,
        offset: u64,
    },
    TruncatedSection {
        section: &'static str,
        offset: u64,
        length: u64,
    },
    OverlappingSections {
        first: &'static str,
        second: &'static str,
    },
    InvalidGlyphTable(ClipGlyphTableError),
    FrameIndexLengthOverflow,
    InvalidFrame {
        index: u64,
        reason: ClipFrameError,
    },
    /// A requested frame index is not in the clip's frame index.
    FrameOutOfRange {
        index: u64,
        count: u64,
    },
    DecodedLimitExceeded {
        bytes: u64,
        maximum: u64,
    },
    /// Requested working storage exceeds the caller's local limit.
    WorkingLimitExceeded {
        bytes: u64,
        maximum: u64,
    },
    /// The caller-owned input exceeds the per-call input length limit.
    InputLimitExceeded {
        bytes: u64,
        maximum: u64,
    },
    /// The shared ledger cannot admit the complete working set.
    SharedBudgetExceeded,
    /// Parsing was cancelled before a complete clip was published.
    Cancelled,
    AllocationFailed,
}

/// The reason a frame index entry or its payload is invalid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipFrameError {
    ZeroDuration,
    NonIncreasingTimestamp,
    InvalidReserved,
    UnsupportedCodec {
        codec: u8,
    },
    UnsupportedFrameKind {
        kind: u8,
    },
    RawLengthMismatch {
        declared: u32,
        expected: u64,
    },
    StoredLengthMismatch {
        declared: u32,
        expected: u32,
    },
    PayloadOutOfBounds,
    PayloadOverlap,
    ChecksumMismatch {
        expected: u32,
        actual: u32,
    },
    GlyphIndexOutOfBounds {
        cell: u64,
        glyph_index: u32,
    },
    /// `codec=1` appears in a clip whose header does not declare the zstd feature.
    FeatureNotDeclared,
    /// The zstd frame header or stream is malformed, uses a dictionary, or fails to decode.
    ZstdInvalid,
    /// The zstd window exceeds the bound derived from the frame's raw length.
    ZstdWindowTooLarge {
        window: u64,
        maximum: u64,
    },
    /// The zstd stream ended before producing exactly the declared raw length.
    DecompressedLengthMismatch {
        expected: u32,
        actual: u64,
    },
    /// The zstd stream would produce more than the declared raw length.
    DecompressionOverrun {
        expected: u32,
    },
    /// Bytes remain in the stored payload after the zstd frame ended.
    TrailingPayloadBytes,
}

impl fmt::Display for ClipReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader { available } => write!(
                formatter,
                "ASCII clip header has {available} bytes; {HEADER_LEN} required"
            ),
            Self::InvalidMagic => formatter.write_str("invalid ASCII clip magic"),
            Self::UnsupportedVersion { version } => {
                write!(formatter, "unsupported ASCII clip version {version}")
            }
            Self::UnsupportedFlags { flags } => {
                write!(formatter, "unsupported ASCII clip flags 0x{flags:04X}")
            }
            Self::InvalidHeaderLength { length } => {
                write!(formatter, "invalid ASCII clip header length {length}")
            }
            Self::InvalidDimensions { columns, rows } => {
                write!(formatter, "invalid ASCII clip dimensions {columns}x{rows}")
            }
            Self::InvalidTimeBase {
                numerator,
                denominator,
            } => write!(
                formatter,
                "unsupported ASCII clip time base {numerator}/{denominator}"
            ),
            Self::InvalidReservedHeader { value } => write!(
                formatter,
                "ASCII clip reserved header field is {value}, expected zero"
            ),
            Self::FrameCountLimitExceeded { count, maximum } => write!(
                formatter,
                "ASCII clip frame count {count} exceeds limit {maximum}"
            ),
            Self::InvalidOffset { section, offset } => {
                write!(formatter, "invalid {section} offset {offset}")
            }
            Self::TruncatedSection {
                section,
                offset,
                length,
            } => write!(
                formatter,
                "{section} at {offset} with length {length} extends past the clip"
            ),
            Self::OverlappingSections { first, second } => {
                write!(formatter, "ASCII clip {first} overlaps {second}")
            }
            Self::InvalidGlyphTable(error) => {
                write!(formatter, "invalid ASCII clip glyph table: {error}")
            }
            Self::FrameIndexLengthOverflow => {
                formatter.write_str("ASCII clip frame-index length overflows")
            }
            Self::InvalidFrame { index, reason } => {
                write!(formatter, "invalid ASCII clip frame {index}: {reason}")
            }
            Self::FrameOutOfRange { index, count } => {
                write!(formatter, "ASCII clip frame {index} is outside 0..{count}")
            }
            Self::DecodedLimitExceeded { bytes, maximum } => write!(
                formatter,
                "ASCII clip decoded data size {bytes} exceeds limit {maximum}"
            ),
            Self::WorkingLimitExceeded { bytes, maximum } => write!(
                formatter,
                "ASCII clip requested working storage {bytes} exceeds limit {maximum}"
            ),
            Self::InputLimitExceeded { bytes, maximum } => write!(
                formatter,
                "ASCII clip input size {bytes} exceeds limit {maximum}"
            ),
            Self::SharedBudgetExceeded => formatter.write_str("shared ASCII clip budget exceeded"),
            Self::Cancelled => formatter.write_str("ASCII clip parsing cancelled"),
            Self::AllocationFailed => {
                formatter.write_str("could not allocate bounded ASCII clip data")
            }
        }
    }
}

impl fmt::Display for ClipFrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDuration => formatter.write_str("duration is zero"),
            Self::NonIncreasingTimestamp => {
                formatter.write_str("presentation timestamps are not increasing")
            }
            Self::InvalidReserved => formatter.write_str("reserved index field is nonzero"),
            Self::UnsupportedCodec { codec } => {
                write!(formatter, "codec {codec} is not supported by the v1 reader")
            }
            Self::UnsupportedFrameKind { kind } => {
                write!(formatter, "frame kind {kind} is not supported by v1")
            }
            Self::RawLengthMismatch { declared, expected } => write!(
                formatter,
                "raw length {declared} does not match expected {expected}"
            ),
            Self::StoredLengthMismatch { declared, expected } => write!(
                formatter,
                "stored length {declared} does not match expected {expected}"
            ),
            Self::PayloadOutOfBounds => formatter.write_str("payload is outside the clip"),
            Self::PayloadOverlap => {
                formatter.write_str("payload overlaps a protected section or another payload")
            }
            Self::ChecksumMismatch { expected, actual } => {
                write!(formatter, "CRC-32 is {actual:08X}, expected {expected:08X}")
            }
            Self::GlyphIndexOutOfBounds { cell, glyph_index } => write!(
                formatter,
                "cell {cell} references glyph {glyph_index} outside the glyph table"
            ),
            Self::FeatureNotDeclared => {
                formatter.write_str("codec 1 (zstd) is used without the clip declaring it")
            }
            Self::ZstdInvalid => formatter.write_str("zstd payload is malformed or unsupported"),
            Self::ZstdWindowTooLarge { window, maximum } => write!(
                formatter,
                "zstd window {window} exceeds the permitted {maximum} bytes"
            ),
            Self::DecompressedLengthMismatch { expected, actual } => write!(
                formatter,
                "zstd payload decoded to {actual} bytes, expected {expected}"
            ),
            Self::DecompressionOverrun { expected } => {
                write!(formatter, "zstd payload decodes beyond {expected} bytes")
            }
            Self::TrailingPayloadBytes => {
                formatter.write_str("bytes follow the end of the zstd frame")
            }
        }
    }
}

impl std::error::Error for ClipReadError {}

/// Parses and fully validates an uncompressed ASCII clip v1 payload.
///
/// The reader honors the format's offsets, checks every protected range and CRC-32, and decodes
/// only complete frames. Zstandard (`codec=1`) is rejected because v1 has no enabled compression
/// feature in its zero-flags header. The decoded-memory ceiling is independent of input size.
pub fn parse_ascii_clip(bytes: &[u8]) -> Result<AsciiClip, ClipReadError> {
    parse_ascii_clip_with_limits(bytes, &ClipReadLimits::default())
}

/// Parses a clip under caller-selected local limits and a shared memory ledger.
pub fn parse_ascii_clip_with_limits(
    bytes: &[u8],
    limits: &ClipReadLimits,
) -> Result<AsciiClip, ClipReadError> {
    parse_ascii_clip_with_poll(bytes, limits, &mut |_| {
        if limits.cancellation.is_cancelled() {
            Err(ClipReadError::Cancelled)
        } else {
            Ok(())
        }
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ParsePhase {
    Header,
    Glyph,
    Index,
    Checksum,
    Sort,
    Validate,
    Decode,
    Publish,
}

fn parse_ascii_clip_with_poll(
    bytes: &[u8],
    limits: &ClipReadLimits,
    poll: &mut impl FnMut(ParsePhase) -> Result<(), ClipReadError>,
) -> Result<AsciiClip, ClipReadError> {
    poll(ParsePhase::Header)?;
    let input_bytes = u64::try_from(bytes.len()).map_err(|_| ClipReadError::AllocationFailed)?;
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
    if flags != 0 {
        return Err(ClipReadError::UnsupportedFlags { flags });
    }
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
    let time_numerator = u32_at(bytes, 28);
    let time_denominator = u32_at(bytes, 32);
    if time_numerator != 1 || time_denominator != 1_000_000 {
        return Err(ClipReadError::InvalidTimeBase {
            numerator: time_numerator,
            denominator: time_denominator,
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

    let cell_count = u64::from(columns)
        .checked_mul(u64::from(rows))
        .ok_or(ClipReadError::InvalidDimensions { columns, rows })?;
    if cell_count == 0 || cell_count > MAX_CELLS_PER_FRAME {
        return Err(ClipReadError::DecodedLimitExceeded {
            bytes: cell_count.saturating_mul(CELL_LEN as u64),
            maximum: MAX_CELLS_PER_FRAME * CELL_LEN as u64,
        });
    }
    let raw_length = cell_count
        .checked_mul(CELL_LEN as u64)
        .ok_or(ClipReadError::FrameIndexLengthOverflow)?;
    let index_length = frame_count
        .checked_mul(FRAME_INDEX_ENTRY_LEN as u64)
        .ok_or(ClipReadError::FrameIndexLengthOverflow)?;
    let index_end = index_offset
        .checked_add(
            usize::try_from(index_length).map_err(|_| ClipReadError::FrameIndexLengthOverflow)?,
        )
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

    let table_end = glyph_table_end(bytes, glyph_offset, glyph_count, poll)?;
    let header_range = (0usize, HEADER_LEN);
    let table_range = (glyph_offset, table_end);
    let index_range = (index_offset, index_end);
    if overlaps(header_range, table_range) {
        return Err(ClipReadError::OverlappingSections {
            first: "header",
            second: "glyph table",
        });
    }
    if overlaps(header_range, index_range) {
        return Err(ClipReadError::OverlappingSections {
            first: "header",
            second: "frame index",
        });
    }
    if overlaps(table_range, index_range) {
        return Err(ClipReadError::OverlappingSections {
            first: "glyph table",
            second: "frame index",
        });
    }

    let decoded_bytes = raw_length
        .checked_mul(frame_count)
        .ok_or(ClipReadError::FrameIndexLengthOverflow)?;
    let max_decoded = limits.max_decoded_bytes.min(MAX_DECODED_BYTES);
    if decoded_bytes > max_decoded {
        return Err(ClipReadError::DecodedLimitExceeded {
            bytes: decoded_bytes,
            maximum: max_decoded,
        });
    }

    // Conservative simultaneous requested capacity: both scratch vectors are charged
    // throughout decoding even though the ranges are no longer needed then.
    let per_frame = (std::mem::size_of::<(i64, u64, usize)>()
        + std::mem::size_of::<(usize, usize)>()
        + std::mem::size_of::<ClipFrame>()) as u64;
    let working_bytes = frame_count
        .checked_mul(per_frame)
        .and_then(|n| n.checked_add(u64::from(glyph_count) * std::mem::size_of::<char>() as u64))
        .and_then(|n| {
            cell_count
                .checked_mul(frame_count)?
                .checked_mul(std::mem::size_of::<ClipCell>() as u64)?
                .checked_add(n)
        })
        .ok_or(ClipReadError::FrameIndexLengthOverflow)?;
    if working_bytes > limits.max_working_bytes {
        return Err(ClipReadError::WorkingLimitExceeded {
            bytes: working_bytes,
            maximum: limits.max_working_bytes,
        });
    }
    let retained_bytes = frame_count
        .checked_mul(std::mem::size_of::<ClipFrame>() as u64)
        .and_then(|n| n.checked_add(u64::from(glyph_count) * std::mem::size_of::<char>() as u64))
        .and_then(|n| {
            cell_count
                .checked_mul(frame_count)?
                .checked_mul(std::mem::size_of::<ClipCell>() as u64)?
                .checked_add(n)
        })
        .ok_or(ClipReadError::FrameIndexLengthOverflow)?;
    // Admit the entire job atomically before any owned storage is allocated.
    // Both permits precede their allocations so error-path drop order frees storage first.
    let mut scratch_permit = limits
        .resources
        .try_reserve_memory(working_bytes)
        .map_err(|_| ClipReadError::SharedBudgetExceeded)?;
    let output_permit = scratch_permit.split(retained_bytes);
    poll(ParsePhase::Glyph)?;
    let glyph_table =
        parse_clip_glyph_table_with_poll(&bytes[glyph_offset..table_end], glyph_count, &mut || {
            poll(ParsePhase::Glyph).map_err(|_| ClipGlyphTableError::Cancelled)
        })
        .map_err(|error| match error {
            ClipGlyphTableError::Cancelled => ClipReadError::Cancelled,
            other => ClipReadError::InvalidGlyphTable(other),
        })?;

    let frame_capacity =
        usize::try_from(frame_count).map_err(|_| ClipReadError::AllocationFailed)?;
    poll(ParsePhase::Index)?;
    let mut entries = exact_vec(frame_capacity).map_err(|_| ClipReadError::AllocationFailed)?;
    poll(ParsePhase::Index)?;
    let mut payload_ranges =
        exact_vec(frame_capacity).map_err(|_| ClipReadError::AllocationFailed)?;
    let mut previous_pts = None;
    for index in 0..frame_count {
        poll(ParsePhase::Index)?;
        let start = index_offset + index as usize * FRAME_INDEX_ENTRY_LEN;
        let entry = &bytes[start..start + FRAME_INDEX_ENTRY_LEN];
        let pts = i64::from_le_bytes(entry[0..8].try_into().expect("fixed-size field"));
        let duration = u64_at(entry, 8);
        let payload_offset_u64 = u64_at(entry, 16);
        let stored_length = u32_at(entry, 24);
        let declared_raw_length = u32_at(entry, 28);
        let codec = entry[32];
        let frame_kind = entry[33];
        let entry_reserved = u16_at(entry, 34);
        let checksum = u32_at(entry, 36);
        let invalid = |reason| ClipReadError::InvalidFrame { index, reason };
        if duration == 0 {
            return Err(invalid(ClipFrameError::ZeroDuration));
        }
        if previous_pts.is_some_and(|previous| pts <= previous) {
            return Err(invalid(ClipFrameError::NonIncreasingTimestamp));
        }
        previous_pts = Some(pts);
        if entry_reserved != 0 {
            return Err(invalid(ClipFrameError::InvalidReserved));
        }
        if codec != 0 {
            return Err(invalid(ClipFrameError::UnsupportedCodec { codec }));
        }
        if frame_kind != 0 {
            return Err(invalid(ClipFrameError::UnsupportedFrameKind {
                kind: frame_kind,
            }));
        }
        if u64::from(declared_raw_length) != raw_length {
            return Err(invalid(ClipFrameError::RawLengthMismatch {
                declared: declared_raw_length,
                expected: raw_length,
            }));
        }
        let expected_stored =
            u32::try_from(raw_length).map_err(|_| ClipReadError::FrameIndexLengthOverflow)?;
        if stored_length != expected_stored {
            return Err(invalid(ClipFrameError::StoredLengthMismatch {
                declared: stored_length,
                expected: expected_stored,
            }));
        }
        let payload_offset = usize::try_from(payload_offset_u64)
            .map_err(|_| invalid(ClipFrameError::PayloadOutOfBounds))?;
        let payload_end = payload_offset
            .checked_add(stored_length as usize)
            .ok_or_else(|| invalid(ClipFrameError::PayloadOutOfBounds))?;
        if payload_end > bytes.len() {
            return Err(invalid(ClipFrameError::PayloadOutOfBounds));
        }
        let payload_range = (payload_offset, payload_end);
        if overlaps(payload_range, header_range)
            || overlaps(payload_range, table_range)
            || overlaps(payload_range, index_range)
        {
            return Err(invalid(ClipFrameError::PayloadOverlap));
        }
        let actual_checksum = crc32(&bytes[payload_offset..payload_end], poll)?;
        if actual_checksum != checksum {
            return Err(invalid(ClipFrameError::ChecksumMismatch {
                expected: checksum,
                actual: actual_checksum,
            }));
        }
        payload_ranges.push(payload_range);
        entries.push((pts, duration, payload_offset));
    }
    sort_ranges(&mut payload_ranges, poll)?;
    for (index, pair) in payload_ranges.windows(2).enumerate() {
        if index % 128 == 0 {
            poll(ParsePhase::Sort)?;
        }
        if pair[0].1 > pair[1].0 {
            return Err(ClipReadError::OverlappingSections {
                first: "frame payload",
                second: "another frame payload",
            });
        }
    }

    let frames = validate_then_decode(
        bytes,
        &entries,
        raw_length as usize,
        glyph_table.glyphs().len(),
        poll,
        |entries, poll| {
            poll(ParsePhase::Decode)?;
            let mut frames =
                exact_vec(frame_capacity).map_err(|_| ClipReadError::AllocationFailed)?;
            for &(pts_us, duration_us, payload_offset) in entries {
                poll(ParsePhase::Decode)?;
                let payload = &bytes[payload_offset..payload_offset + raw_length as usize];
                let mut cells =
                    exact_vec(cell_count as usize).map_err(|_| ClipReadError::AllocationFailed)?;
                for (index, chunk) in payload.as_chunks::<CELL_LEN>().0.iter().enumerate() {
                    if index % 128 == 0 {
                        poll(ParsePhase::Decode)?;
                    }
                    let glyph_index =
                        u32::from_le_bytes(chunk[0..4].try_into().expect("fixed-size field"));
                    cells.push(ClipCell {
                        glyph_index,
                        foreground: [chunk[4], chunk[5], chunk[6], chunk[7]],
                        background: [chunk[8], chunk[9], chunk[10], chunk[11]],
                    });
                }
                frames.push(ClipFrame {
                    pts_us,
                    duration_us,
                    cells,
                });
            }
            Ok(frames)
        },
    )?;
    let clip = AsciiClip {
        columns,
        rows,
        glyphs: glyph_table,
        frames,
        _memory_permit: output_permit,
    };
    poll(ParsePhase::Publish)?;
    limits
        .cancellation
        .commit_if_not_cancelled(|| clip)
        .map_err(|_| ClipReadError::Cancelled)
}

// Keeping validation and decoding as separate phases prevents any decoded-output
// allocation until even the last frame's references have been checked.
fn validate_then_decode<T>(
    bytes: &[u8],
    entries: &[(i64, u64, usize)],
    raw_length: usize,
    glyph_count: usize,
    poll: &mut impl FnMut(ParsePhase) -> Result<(), ClipReadError>,
    decode: impl FnOnce(
        &[(i64, u64, usize)],
        &mut dyn FnMut(ParsePhase) -> Result<(), ClipReadError>,
    ) -> Result<T, ClipReadError>,
) -> Result<T, ClipReadError> {
    for (index, &(_, _, payload_offset)) in entries.iter().enumerate() {
        poll(ParsePhase::Validate)?;
        let payload = &bytes[payload_offset..payload_offset + raw_length];
        for (cell, chunk) in payload.as_chunks::<CELL_LEN>().0.iter().enumerate() {
            if cell % 128 == 0 {
                poll(ParsePhase::Validate)?;
            }
            let glyph_index = u32::from_le_bytes(chunk[0..4].try_into().expect("fixed-size field"));
            if glyph_index as usize >= glyph_count {
                return Err(ClipReadError::InvalidFrame {
                    index: index as u64,
                    reason: ClipFrameError::GlyphIndexOutOfBounds {
                        cell: cell as u64,
                        glyph_index,
                    },
                });
            }
        }
    }
    decode(entries, poll)
}

pub(crate) fn glyph_table_end(
    bytes: &[u8],
    offset: usize,
    count: u32,
    poll: &mut impl FnMut(ParsePhase) -> Result<(), ClipReadError>,
) -> Result<usize, ClipReadError> {
    if offset < HEADER_LEN || offset > bytes.len() {
        return Err(ClipReadError::InvalidOffset {
            section: "glyph table",
            offset: offset as u64,
        });
    }
    let mut cursor = offset;
    for index in 0..count {
        if index % 128 == 0 {
            poll(ParsePhase::Glyph)?;
        }
        let available = bytes.len().saturating_sub(cursor);
        if available < 2 {
            return Err(ClipReadError::InvalidGlyphTable(
                ClipGlyphTableError::TruncatedLengthPrefix { index, available },
            ));
        }
        let length = u16_at(bytes, cursor);
        cursor += 2;
        if !(1..=32).contains(&length) {
            return Err(ClipReadError::InvalidGlyphTable(
                ClipGlyphTableError::InvalidGlyphLength { index, length },
            ));
        }
        let available = bytes.len().saturating_sub(cursor);
        if available < usize::from(length) {
            return Err(ClipReadError::InvalidGlyphTable(
                ClipGlyphTableError::TruncatedGlyphBytes {
                    index,
                    length,
                    available,
                },
            ));
        }
        cursor += usize::from(length);
    }
    Ok(cursor)
}

// In-place heapsort bounds work between cancellation checks without allocating scratch.
pub(crate) fn sort_ranges(
    ranges: &mut [(usize, usize)],
    poll: &mut impl FnMut(ParsePhase) -> Result<(), ClipReadError>,
) -> Result<(), ClipReadError> {
    fn sift(ranges: &mut [(usize, usize)], mut root: usize, end: usize) {
        while root < end / 2 {
            let mut child = root * 2 + 1;
            if child + 1 < end && ranges[child].0 < ranges[child + 1].0 {
                child += 1;
            }
            if ranges[root].0 >= ranges[child].0 {
                break;
            }
            ranges.swap(root, child);
            root = child;
        }
    }

    for root in (0..ranges.len() / 2).rev() {
        poll(ParsePhase::Sort)?;
        let len = ranges.len();
        sift(ranges, root, len);
    }
    for end in (1..ranges.len()).rev() {
        poll(ParsePhase::Sort)?;
        ranges.swap(0, end);
        sift(ranges, 0, end);
    }
    Ok(())
}

pub(crate) fn usize_offset(offset: u64, section: &'static str) -> Result<usize, ClipReadError> {
    usize::try_from(offset).map_err(|_| ClipReadError::InvalidOffset { section, offset })
}

pub(crate) fn overlaps(first: (usize, usize), second: (usize, usize)) -> bool {
    first.0 < first.1 && second.0 < second.1 && first.0 < second.1 && second.0 < first.1
}

pub(crate) fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

pub(crate) fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("fixed-size field"),
    )
}

pub(crate) fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("fixed-size field"),
    )
}

pub(crate) fn crc32(
    bytes: &[u8],
    poll: &mut impl FnMut(ParsePhase) -> Result<(), ClipReadError>,
) -> Result<u32, ClipReadError> {
    let mut crc = !0u32;
    for (index, byte) in bytes.iter().enumerate() {
        if index % 1024 == 0 {
            poll(ParsePhase::Checksum)?;
        }
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    Ok(!crc)
}

#[cfg(test)]
mod validation_tests {
    use super::*;

    #[test]
    fn late_invalid_glyph_never_enters_decoded_allocation_phase() {
        let mut payloads = [0u8; CELL_LEN * 2];
        payloads[CELL_LEN..CELL_LEN + 4].copy_from_slice(&1u32.to_le_bytes());
        let entries = [(0, 1, 0), (1, 1, CELL_LEN)];
        let mut decode_called = false;
        let result =
            validate_then_decode(&payloads, &entries, CELL_LEN, 1, &mut |_| Ok(()), |_, _| {
                decode_called = true;
                Ok(())
            });
        assert_eq!(
            result,
            Err(ClipReadError::InvalidFrame {
                index: 1,
                reason: ClipFrameError::GlyphIndexOutOfBounds {
                    cell: 0,
                    glyph_index: 1,
                },
            })
        );
        assert!(!decode_called);
        payloads[CELL_LEN..CELL_LEN + 4].copy_from_slice(&0u32.to_le_bytes());
        validate_then_decode(&payloads, &entries, CELL_LEN, 1, &mut |_| Ok(()), |_, _| {
            decode_called = true;
            Ok(())
        })
        .unwrap();
        assert!(decode_called);
    }

    fn wide_clip() -> Vec<u8> {
        let glyph_offset = HEADER_LEN;
        let index_offset = glyph_offset + 3;
        let payload_offset = index_offset + FRAME_INDEX_ENTRY_LEN;
        let payload_len = 512 * CELL_LEN;
        let mut bytes = vec![0; payload_offset + payload_len];
        bytes[..8].copy_from_slice(b"ASCIICL1");
        bytes[8..10].copy_from_slice(&1u16.to_le_bytes());
        bytes[12..16].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        bytes[16..20].copy_from_slice(&512u32.to_le_bytes());
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
        bytes[24..28].copy_from_slice(&1u32.to_le_bytes());
        bytes[28..32].copy_from_slice(&1u32.to_le_bytes());
        bytes[32..36].copy_from_slice(&1_000_000u32.to_le_bytes());
        bytes[36..44].copy_from_slice(&1u64.to_le_bytes());
        bytes[44..52].copy_from_slice(&(glyph_offset as u64).to_le_bytes());
        bytes[52..60].copy_from_slice(&(index_offset as u64).to_le_bytes());
        bytes[glyph_offset..index_offset].copy_from_slice(&[1, 0, b'A']);
        bytes[index_offset + 8..index_offset + 16].copy_from_slice(&1u64.to_le_bytes());
        bytes[index_offset + 16..index_offset + 24]
            .copy_from_slice(&(payload_offset as u64).to_le_bytes());
        bytes[index_offset + 24..index_offset + 28]
            .copy_from_slice(&(payload_len as u32).to_le_bytes());
        bytes[index_offset + 28..index_offset + 32]
            .copy_from_slice(&(payload_len as u32).to_le_bytes());
        let checksum = crc32(&bytes[payload_offset..], &mut |_| Ok(())).unwrap();
        bytes[index_offset + 36..index_offset + 40].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    #[test]
    fn cancellation_during_checksum_validation_and_decoding_releases_the_job() {
        let bytes = wide_clip();
        for (target, cancel_at) in [
            (ParsePhase::Glyph, 2),
            (ParsePhase::Index, 2),
            (ParsePhase::Checksum, 2),
            (ParsePhase::Validate, 3),
            (ParsePhase::Decode, 4),
            (ParsePhase::Publish, 1),
        ] {
            let mut limits = ClipReadLimits::default();
            let mut visits = 0;
            let result = parse_ascii_clip_with_poll(&bytes, &limits, &mut |phase| {
                if phase == target {
                    visits += 1;
                    if visits == cancel_at {
                        assert!(limits.resources.cpu_bytes_in_use() > 0);
                        limits.cancellation.cancel();
                    }
                }
                if limits.cancellation.is_cancelled() {
                    Err(ClipReadError::Cancelled)
                } else {
                    Ok(())
                }
            });
            assert_eq!(result, Err(ClipReadError::Cancelled));
            assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
            assert_eq!(
                parse_ascii_clip_with_limits(&bytes, &limits),
                Err(ClipReadError::Cancelled)
            );
            limits.cancellation = Arc::new(CancellationToken::new());
            let clip = parse_ascii_clip_with_limits(&bytes, &limits).unwrap();
            assert_eq!(clip.frames()[0].cells().len(), 512);
            assert!(limits.resources.cpu_bytes_in_use() > 0);
            drop(clip);
            assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
        }
    }

    #[test]
    fn cross_thread_cancellation_during_cell_decode_releases_storage() {
        use std::sync::mpsc;

        let bytes = wide_clip();
        let mut limits = ClipReadLimits::default();
        let (ready_tx, ready_rx) = mpsc::sync_channel(0);
        let (resume_tx, resume_rx) = mpsc::sync_channel(0);
        let (ready, reserved_during_decode, result) = std::thread::scope(|scope| {
            let worker_bytes = &bytes;
            let worker_limits = &limits;
            let worker = scope.spawn(move || {
                let mut decode_checks = 0;
                parse_ascii_clip_with_poll(worker_bytes, worker_limits, &mut |phase| {
                    if phase == ParsePhase::Decode {
                        decode_checks += 1;
                        if decode_checks == 4 {
                            let _ = ready_tx.send(());
                            let _ = resume_rx.recv();
                        }
                    }
                    if worker_limits.cancellation.is_cancelled() {
                        Err(ClipReadError::Cancelled)
                    } else {
                        Ok(())
                    }
                })
            });
            let ready = ready_rx.recv().is_ok();
            let reserved = limits.resources.cpu_bytes_in_use();
            limits.cancellation.cancel();
            let _ = resume_tx.send(());
            (ready, reserved, worker.join())
        });
        let result = result.unwrap();
        assert!(ready);
        assert!(reserved_during_decode > 0);
        assert_eq!(result, Err(ClipReadError::Cancelled));
        assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
        limits.cancellation = Arc::new(CancellationToken::new());
        let clip = parse_ascii_clip_with_limits(&bytes, &limits).unwrap();
        assert_eq!(clip.frames()[0].cells().len(), 512);
        drop(clip);
        assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
    }

    #[test]
    fn seeded_payload_overlap_matches_pairwise_oracle() {
        let limits = ClipReadLimits::default();
        let template = wide_clip();
        let index_offset = HEADER_LEN + 3;
        let mut seed = 0x7d52_90f4_3b61_c8a1u64;
        let checksum = crc32(&[0; CELL_LEN], &mut |_| Ok(())).unwrap();

        for case in 0..300usize {
            let count = case % 33;
            let payload_base = index_offset + count * FRAME_INDEX_ENTRY_LEN;
            let mut bytes = vec![0; payload_base + 1024 + CELL_LEN];
            bytes[..index_offset].copy_from_slice(&template[..index_offset]);
            bytes[16..20].copy_from_slice(&1u32.to_le_bytes());
            bytes[36..44].copy_from_slice(&(count as u64).to_le_bytes());
            let mut starts = Vec::with_capacity(count);
            for index in 0..count {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let start = ((seed >> 32) as usize) % 1024;
                starts.push(start);
                let entry = index_offset + index * FRAME_INDEX_ENTRY_LEN;
                bytes[entry..entry + 8].copy_from_slice(&(index as i64).to_le_bytes());
                bytes[entry + 8..entry + 16].copy_from_slice(&1u64.to_le_bytes());
                bytes[entry + 16..entry + 24]
                    .copy_from_slice(&((payload_base + start) as u64).to_le_bytes());
                bytes[entry + 24..entry + 28].copy_from_slice(&(CELL_LEN as u32).to_le_bytes());
                bytes[entry + 28..entry + 32].copy_from_slice(&(CELL_LEN as u32).to_le_bytes());
                bytes[entry + 36..entry + 40].copy_from_slice(&checksum.to_le_bytes());
            }
            let overlap = starts.iter().enumerate().any(|(i, &first)| {
                starts[i + 1..]
                    .iter()
                    .any(|&second| first < second + CELL_LEN && second < first + CELL_LEN)
            });
            let result = parse_ascii_clip_with_limits(&bytes, &limits);
            if overlap {
                assert!(
                    matches!(
                        result,
                        Err(ClipReadError::OverlappingSections {
                            first: "frame payload",
                            second: "another frame payload"
                        })
                    ),
                    "case {case}"
                );
            } else {
                let clip = result.expect("pairwise-disjoint frames must parse");
                assert_eq!(clip.frames().len(), count, "case {case}");
                drop(clip);
            }
            assert_eq!(limits.resources.cpu_bytes_in_use(), 0, "case {case}");
        }
        let clip = parse_ascii_clip_with_limits(&template, &limits).unwrap();
        drop(clip);
        assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
    }

    #[test]
    fn range_sort_checks_cancellation_and_sorts_without_extra_storage() {
        let mut ranges = [(8, 9), (1, 2), (5, 6), (3, 4), (0, 1)];
        let mut visits = 0;
        assert_eq!(
            sort_ranges(&mut ranges, &mut |_| {
                visits += 1;
                if visits == 3 {
                    Err(ClipReadError::Cancelled)
                } else {
                    Ok(())
                }
            }),
            Err(ClipReadError::Cancelled)
        );
        sort_ranges(&mut ranges, &mut |_| Ok(())).unwrap();
        assert!(ranges.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    }
}
