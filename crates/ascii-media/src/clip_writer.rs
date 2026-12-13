//! Deterministic streaming writer for ASCII clip v1 complete frames with rational timing.
//!
//! [`ClipWriter`] serializes the exact draft v1 layout: the 64-byte header, the glyph table, the
//! 40-byte frame index, then frame payloads of 12-byte cells. Frames are streamed to the sink one
//! at a time through bounded scratch, so a whole uncompressed clip is never held in memory. The
//! frame count is declared up front; the index is written after the payloads are known and the
//! finished image is read back and verified before a [`ClipWriteReceipt`] is produced. A failure
//! at any point (cancellation, short write, full disk, invalid glyph) yields no receipt, and every
//! memory reservation is released when the writer is dropped. Destination transactions and
//! overwrite policy belong to the caller (VID-014), not to this module.

use crate::clip::MAX_CLIP_GLYPH_COUNT;
use crate::clip_codec::{CLIP_FLAG_ZSTD, ClipReadFailure, ClipReader, glyph_table_identity};
use crate::clip_reader::{
    CELL_LEN, ClipReadError, ClipReadLimits, FRAME_INDEX_ENTRY_LEN, HEADER_LEN,
    MAX_CELLS_PER_FRAME, MAX_DECODED_BYTES, MAX_FRAME_COUNT, ParsePhase, crc32,
};
use crate::resources::{DecodeResources, MemoryPermit, exact_vec};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, CancellationToken, GlyphTableId, is_supported_single_cell_scalar,
};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

const MICROS_PER_SECOND: u128 = 1_000_000;
const MAX_FONT_IDENTITY_BYTES: usize = 256;
const IO_CHUNK: usize = 8 * 1024;

/// Which per-frame payload codec the writer emits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipWriteCodec {
    /// Mandatory baseline: uncompressed cells (`codec=0`).
    Raw,
    /// Optional zstd frames (`codec=1`); requires the `clip-zstd` feature and sets header flag bit 0.
    Zstd,
}

/// A positive rational frame rate in frames per second, `numerator / denominator`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClipFrameRate {
    /// Frames in each `denominator` seconds.
    pub numerator: u32,
    /// Seconds spanned by `numerator` frames.
    pub denominator: u32,
}

impl ClipFrameRate {
    /// NTSC 30000/1001 frames per second.
    pub const NTSC_30: Self = Self {
        numerator: 30_000,
        denominator: 1001,
    };

    /// Returns the presentation timestamp of frame `index` in microseconds.
    ///
    /// The value is `round(index * 1_000_000 * denominator / numerator)`, ties rounded up, computed
    /// exactly in 128-bit arithmetic for every `index` independently. Timestamps are never built
    /// by adding a rounded duration, so no drift accumulates. `index == frame_count` is the end of
    /// the last frame under the final-frame policy of [`Self::duration_us`].
    pub fn pts_us(self, index: u64) -> Result<i64, ClipWriteError> {
        if self.numerator == 0 || self.denominator == 0 {
            return Err(ClipWriteError::InvalidFrameRate {
                numerator: self.numerator,
                denominator: self.denominator,
            });
        }
        let numerator = u128::from(self.numerator);
        let scaled = u128::from(index)
            .checked_mul(MICROS_PER_SECOND)
            .and_then(|value| value.checked_mul(u128::from(self.denominator)))
            .ok_or(ClipWriteError::TimestampOverflow { frame: index })?;
        let rounded = scaled
            .checked_mul(2)
            .and_then(|value| value.checked_add(numerator))
            .ok_or(ClipWriteError::TimestampOverflow { frame: index })?
            / (numerator * 2);
        i64::try_from(rounded).map_err(|_| ClipWriteError::TimestampOverflow { frame: index })
    }

    /// Returns the duration of frame `index` in microseconds: `pts_us(index + 1) - pts_us(index)`.
    ///
    /// Policy: every frame, including the last, lasts until the rational timestamp of the next
    /// frame slot, so the final frame ends at `pts_us(frame_count)`. A duration that rounds to
    /// zero (rates above about 1,000,000 fps) is unrepresentable and an error.
    pub fn duration_us(self, index: u64) -> Result<u64, ClipWriteError> {
        let start = self.pts_us(index)?;
        let next = self.pts_us(
            index
                .checked_add(1)
                .ok_or(ClipWriteError::TimestampOverflow { frame: index })?,
        )?;
        match u64::try_from(next - start) {
            Ok(duration) if duration > 0 => Ok(duration),
            _ => Err(ClipWriteError::UnrepresentableRate {
                numerator: self.numerator,
                denominator: self.denominator,
                frame: index,
            }),
        }
    }
}

/// Limits and shared state for one writer.
#[derive(Clone, Debug)]
pub struct ClipWriteLimits {
    /// Maximum scratch plus index bytes this writer may reserve on the shared ledger.
    pub max_working_bytes: u64,
    /// Shared ledger; reservations are released when the writer is dropped or finished.
    pub resources: DecodeResources,
    /// Cancellation may be requested from another thread; checked per frame and per CRC block.
    pub cancellation: Arc<CancellationToken>,
}

impl Default for ClipWriteLimits {
    fn default() -> Self {
        Self {
            max_working_bytes: 128 * 1024 * 1024,
            resources: DecodeResources::new(u32::MAX, 128 * 1024 * 1024),
            cancellation: Arc::new(CancellationToken::new()),
        }
    }
}

/// Everything needed to start a clip.
#[derive(Clone, Debug)]
pub struct ClipWriterConfig {
    /// Grid columns (positive).
    pub columns: u32,
    /// Grid rows (positive).
    pub rows: u32,
    /// Glyph table in serialized order; each entry must be a supported single-cell scalar.
    pub glyphs: Vec<char>,
    /// Exact rational frame rate used to derive every timestamp and duration.
    pub frame_rate: ClipFrameRate,
    /// Exact number of frames that will be pushed; finishing with a different count fails.
    pub frame_count: u64,
    /// Payload codec.
    pub codec: ClipWriteCodec,
    /// Optional font identity (for example a package font id) echoed in the receipt for the
    /// enclosing package. It is not written to the clip: the v1 header has no such field and font
    /// licenses live in package metadata. At most 256 bytes without control characters.
    pub font_identity: Option<String>,
    /// Resource and cancellation limits.
    pub limits: ClipWriteLimits,
}

/// A clip writing failure with its precise cause. No variant is ever accompanied by a receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipWriteError {
    /// Columns or rows are zero.
    InvalidDimensions { columns: u32, rows: u32 },
    /// One frame would exceed the 1,048,576-cell or 64 MiB decoded limits.
    FrameTooLarge { cells: u64 },
    /// The frame rate has a zero numerator or denominator.
    InvalidFrameRate { numerator: u32, denominator: u32 },
    /// A timestamp does not fit a signed 64-bit microsecond count (or 128-bit intermediate).
    TimestampOverflow { frame: u64 },
    /// The rate yields a zero-length frame duration at this frame.
    UnrepresentableRate {
        numerator: u32,
        denominator: u32,
        frame: u64,
    },
    /// The declared frame count exceeds the 65,536-frame format limit.
    FrameCountLimitExceeded { count: u64, maximum: u64 },
    /// The glyph table exceeds 4096 entries.
    GlyphCountLimitExceeded { count: usize, maximum: u32 },
    /// A glyph is outside the supported single-cell repertoire.
    UnsupportedGlyph { index: u32, character: char },
    /// The font identity is too long or contains control characters.
    InvalidFontIdentity,
    /// `ClipWriteCodec::Zstd` was requested but the `clip-zstd` feature is not enabled.
    ZstdNotAvailable,
    /// A pushed frame's cell count differs from `columns * rows`.
    FrameShapeMismatch { expected: u64, actual: u64 },
    /// A pushed frame references a glyph beyond the table.
    GlyphIndexOutOfRange {
        frame: u64,
        cell: u64,
        glyph: u32,
        glyph_count: u32,
    },
    /// A pushed `AsciiFrame` was built for a different glyph table.
    GlyphTableMismatch,
    /// More frames were pushed than declared.
    TooManyFrames { declared: u64 },
    /// `finish` was called before all declared frames were pushed.
    IncompleteClip { declared: u64, written: u64 },
    /// A zstd payload exceeded the reader-compatible stored-length bound.
    StoredLengthExceeded {
        frame: u64,
        stored: u64,
        maximum: u64,
    },
    /// An offset, length or count overflowed its field.
    LengthOverflow,
    /// The shared ledger or working limit refused the writer's reservation.
    BudgetExceeded,
    /// Storage allocation failed.
    AllocationFailed,
    /// The operation was cancelled.
    Cancelled,
    /// The sink failed (short write, full disk, seek or read-back failure).
    Io {
        operation: &'static str,
        kind: io::ErrorKind,
    },
    /// The finalized output did not read back identical to what was written.
    VerificationFailed { reason: &'static str },
    /// A previous failure poisoned this writer; start a new clip.
    Failed,
}

impl fmt::Display for ClipWriteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { columns, rows } => {
                write!(
                    formatter,
                    "clip dimensions {columns}x{rows} must be positive"
                )
            }
            Self::FrameTooLarge { cells } => {
                write!(
                    formatter,
                    "clip frame of {cells} cells exceeds the format limit"
                )
            }
            Self::InvalidFrameRate {
                numerator,
                denominator,
            } => write!(
                formatter,
                "frame rate {numerator}/{denominator} is not positive"
            ),
            Self::TimestampOverflow { frame } => {
                write!(formatter, "timestamp of frame {frame} is not representable")
            }
            Self::UnrepresentableRate {
                numerator,
                denominator,
                frame,
            } => write!(
                formatter,
                "frame rate {numerator}/{denominator} gives frame {frame} a zero duration"
            ),
            Self::FrameCountLimitExceeded { count, maximum } => {
                write!(formatter, "frame count {count} exceeds the limit {maximum}")
            }
            Self::GlyphCountLimitExceeded { count, maximum } => {
                write!(formatter, "glyph count {count} exceeds the limit {maximum}")
            }
            Self::UnsupportedGlyph { index, character } => write!(
                formatter,
                "glyph {index} U+{:04X} is not a supported single-cell scalar",
                *character as u32
            ),
            Self::InvalidFontIdentity => formatter.write_str("invalid font identity"),
            Self::ZstdNotAvailable => {
                formatter.write_str("zstd clips require the clip-zstd feature")
            }
            Self::FrameShapeMismatch { expected, actual } => {
                write!(
                    formatter,
                    "frame has {actual} cells but the clip grid has {expected}"
                )
            }
            Self::GlyphIndexOutOfRange {
                frame,
                cell,
                glyph,
                glyph_count,
            } => write!(
                formatter,
                "frame {frame} cell {cell} uses glyph {glyph} but the table has {glyph_count}"
            ),
            Self::GlyphTableMismatch => formatter.write_str("frame glyph table identity differs"),
            Self::TooManyFrames { declared } => {
                write!(
                    formatter,
                    "more than the declared {declared} frames were pushed"
                )
            }
            Self::IncompleteClip { declared, written } => {
                write!(
                    formatter,
                    "only {written} of {declared} declared frames were written"
                )
            }
            Self::StoredLengthExceeded {
                frame,
                stored,
                maximum,
            } => write!(
                formatter,
                "frame {frame} stored length {stored} exceeds the reader bound {maximum}"
            ),
            Self::LengthOverflow => formatter.write_str("clip length arithmetic overflowed"),
            Self::BudgetExceeded => formatter.write_str("clip writer budget exceeded"),
            Self::AllocationFailed => formatter.write_str("could not allocate clip writer storage"),
            Self::Cancelled => formatter.write_str("clip writing cancelled"),
            Self::Io { operation, kind } => write!(formatter, "clip {operation} failed: {kind}"),
            Self::VerificationFailed { reason } => {
                write!(formatter, "finalized clip failed verification: {reason}")
            }
            Self::Failed => formatter.write_str("clip writer already failed"),
        }
    }
}

impl std::error::Error for ClipWriteError {}

fn io_error(operation: &'static str) -> impl FnOnce(io::Error) -> ClipWriteError {
    move |error| ClipWriteError::Io {
        operation,
        kind: error.kind(),
    }
}

/// Proof that a complete clip was written and read back; produced only on full success.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClipWriteReceipt {
    /// Total bytes written to the sink starting at its initial position.
    pub total_bytes: u64,
    /// Number of complete frames.
    pub frame_count: u64,
    /// SHA-256 of the finalized bytes, for package/fixture hashes.
    pub sha256: [u8; 32],
    /// Glyph table identity shared by every frame read from this clip.
    pub glyph_table_id: GlyphTableId,
    /// Glyph table in serialized order, retained for the enclosing package.
    pub glyphs: Vec<char>,
    /// The caller's font identity, retained for the enclosing package (not stored in the clip).
    pub font_identity: Option<String>,
    /// Grid columns.
    pub columns: u32,
    /// Grid rows.
    pub rows: u32,
    /// Codec used for every frame.
    pub codec: ClipWriteCodec,
}

impl ClipWriteReceipt {
    /// Opens `bytes` (the finalized image) with a fresh [`ClipReader`] and reads and validates
    /// every frame, checking the count, grid, glyph identity and timestamps against this receipt.
    pub fn verify_with_reader(
        &self,
        bytes: &[u8],
        limits: &ClipReadLimits,
        frame_rate: ClipFrameRate,
    ) -> Result<(), ClipWriteError> {
        let fail = |reason| ClipWriteError::VerificationFailed { reason };
        let mut reader = ClipReader::open(bytes, limits, 0)
            .map_err(|_| fail("reader refused the finalized clip"))?;
        if reader.frame_count() != self.frame_count
            || reader.glyph_table_id() != self.glyph_table_id
            || reader.glyphs() != self.glyphs.as_slice()
            || reader.grid_size().columns() != self.columns
            || reader.grid_size().rows() != self.rows
        {
            return Err(fail("reader metadata differs from the receipt"));
        }
        let cells = u64::from(self.columns) * u64::from(self.rows);
        let budget = Budget::new(
            cells.saturating_mul(CELL_LEN as u64).max(1),
            cells.saturating_mul(CELL_LEN as u64).max(1),
            cells.max(1),
        );
        for index in 0..self.frame_count {
            let frame = reader
                .read_frame_detailed(index, &budget)
                .map_err(|_: ClipReadFailure| fail("reader rejected a frame"))?;
            if frame.pts_us() != frame_rate.pts_us(index)?
                || frame.duration_us() != frame_rate.duration_us(index)?
            {
                return Err(fail("reader timestamps differ from the rational reference"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct WrittenEntry {
    pts_us: i64,
    duration_us: u64,
    payload_offset: u64,
    stored_length: u32,
    raw_length: u32,
    codec: u8,
    crc32: u32,
}

impl WrittenEntry {
    fn to_bytes(self) -> [u8; FRAME_INDEX_ENTRY_LEN] {
        let mut bytes = [0u8; FRAME_INDEX_ENTRY_LEN];
        bytes[0..8].copy_from_slice(&self.pts_us.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.duration_us.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.payload_offset.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.stored_length.to_le_bytes());
        bytes[28..32].copy_from_slice(&self.raw_length.to_le_bytes());
        bytes[32] = self.codec;
        // bytes[33] frame_kind = 0 (complete frame); bytes[34..36] reserved = 0.
        bytes[36..40].copy_from_slice(&self.crc32.to_le_bytes());
        bytes
    }
}

/// Streaming writer of one ASCII clip v1 image to a seekable, readable sink.
///
/// The sink must support `Write + Read + Seek` (a `std::fs::File` or `std::io::Cursor`) so the
/// index can be filled in and the finished image verified by reading it back. All positions are
/// relative to the sink's position when the writer was created.
#[derive(Debug)]
pub struct ClipWriter<W: Write + Read + Seek> {
    sink: W,
    start: u64,
    config: ClipWriterConfig,
    header: [u8; HEADER_LEN],
    glyph_bytes: Vec<u8>,
    glyph_table_id: GlyphTableId,
    index_offset: u64,
    next_payload: u64,
    raw_length: usize,
    raw: Vec<u8>,
    entries: Vec<WrittenEntry>,
    failed: bool,
    // Released after the storage it charges.
    _permit: MemoryPermit,
}

impl<W: Write + Read + Seek> ClipWriter<W> {
    /// Validates `config`, reserves bounded scratch and writes the header, glyph table and a
    /// zeroed index region to `sink`.
    pub fn new(mut sink: W, config: ClipWriterConfig) -> Result<Self, ClipWriteError> {
        let cancellation = Arc::clone(&config.limits.cancellation);
        let cancelled = || {
            if cancellation.is_cancelled() {
                Err(ClipWriteError::Cancelled)
            } else {
                Ok(())
            }
        };
        cancelled()?;
        if config.columns == 0 || config.rows == 0 {
            return Err(ClipWriteError::InvalidDimensions {
                columns: config.columns,
                rows: config.rows,
            });
        }
        let cells = u64::from(config.columns) * u64::from(config.rows);
        let raw_bytes = cells * CELL_LEN as u64;
        if cells > MAX_CELLS_PER_FRAME || raw_bytes > MAX_DECODED_BYTES {
            return Err(ClipWriteError::FrameTooLarge { cells });
        }
        if config.frame_count > MAX_FRAME_COUNT {
            return Err(ClipWriteError::FrameCountLimitExceeded {
                count: config.frame_count,
                maximum: MAX_FRAME_COUNT,
            });
        }
        if config.glyphs.len() > MAX_CLIP_GLYPH_COUNT as usize {
            return Err(ClipWriteError::GlyphCountLimitExceeded {
                count: config.glyphs.len(),
                maximum: MAX_CLIP_GLYPH_COUNT,
            });
        }
        for (index, character) in config.glyphs.iter().enumerate() {
            if !is_supported_single_cell_scalar(*character) {
                return Err(ClipWriteError::UnsupportedGlyph {
                    index: index as u32,
                    character: *character,
                });
            }
        }
        if let Some(identity) = &config.font_identity
            && (identity.is_empty()
                || identity.len() > MAX_FONT_IDENTITY_BYTES
                || identity.chars().any(char::is_control))
        {
            return Err(ClipWriteError::InvalidFontIdentity);
        }
        if config.codec == ClipWriteCodec::Zstd && !cfg!(feature = "clip-zstd") {
            return Err(ClipWriteError::ZstdNotAvailable);
        }
        // Validates the rate and that every frame (and the final end time) is representable
        // before any byte is written.
        let rate = config.frame_rate;
        rate.pts_us(0)?;
        if config.frame_count > 0 {
            rate.duration_us(0)?;
            rate.duration_us(config.frame_count - 1)?;
        }

        let raw_length = usize::try_from(raw_bytes).map_err(|_| ClipWriteError::LengthOverflow)?;
        let frame_count =
            usize::try_from(config.frame_count).map_err(|_| ClipWriteError::LengthOverflow)?;
        let mut glyph_bytes = Vec::new();
        for character in &config.glyphs {
            let mut buffer = [0u8; 4];
            let text = character.encode_utf8(&mut buffer);
            glyph_bytes.extend_from_slice(&(text.len() as u16).to_le_bytes());
            glyph_bytes.extend_from_slice(text.as_bytes());
        }
        let glyph_table_id = glyph_table_identity(&config.glyphs);

        let compress_scratch = if config.codec == ClipWriteCodec::Zstd {
            max_stored(raw_length)
        } else {
            0
        };
        let reserved = (raw_length as u64)
            .checked_add(compress_scratch as u64)
            .and_then(|total| {
                total.checked_add(
                    (frame_count as u64).checked_mul(std::mem::size_of::<WrittenEntry>() as u64)?,
                )
            })
            .and_then(|total| total.checked_add(glyph_bytes.len() as u64))
            .ok_or(ClipWriteError::LengthOverflow)?;
        if reserved > config.limits.max_working_bytes {
            return Err(ClipWriteError::BudgetExceeded);
        }
        let permit = config
            .limits
            .resources
            .try_reserve_memory(reserved)
            .map_err(|_| ClipWriteError::BudgetExceeded)?;
        let mut raw = exact_vec::<u8>(raw_length).map_err(|()| ClipWriteError::AllocationFailed)?;
        raw.resize(raw_length, 0);
        let entries = exact_vec::<WrittenEntry>(frame_count)
            .map_err(|()| ClipWriteError::AllocationFailed)?;

        let glyph_offset = HEADER_LEN as u64;
        let index_offset = glyph_offset + glyph_bytes.len() as u64;
        let index_length = config
            .frame_count
            .checked_mul(FRAME_INDEX_ENTRY_LEN as u64)
            .ok_or(ClipWriteError::LengthOverflow)?;
        let next_payload = index_offset
            .checked_add(index_length)
            .ok_or(ClipWriteError::LengthOverflow)?;

        let mut header = [0u8; HEADER_LEN];
        header[0..8].copy_from_slice(b"ASCIICL1");
        header[8..10].copy_from_slice(&1u16.to_le_bytes());
        let flags = if config.codec == ClipWriteCodec::Zstd {
            CLIP_FLAG_ZSTD
        } else {
            0
        };
        header[10..12].copy_from_slice(&flags.to_le_bytes());
        header[12..16].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        header[16..20].copy_from_slice(&config.columns.to_le_bytes());
        header[20..24].copy_from_slice(&config.rows.to_le_bytes());
        header[24..28].copy_from_slice(&(config.glyphs.len() as u32).to_le_bytes());
        header[28..32].copy_from_slice(&1u32.to_le_bytes());
        header[32..36].copy_from_slice(&1_000_000u32.to_le_bytes());
        header[36..44].copy_from_slice(&config.frame_count.to_le_bytes());
        header[44..52].copy_from_slice(&glyph_offset.to_le_bytes());
        header[52..60].copy_from_slice(&index_offset.to_le_bytes());
        // header[60..64] reserved = 0.

        let start = sink.stream_position().map_err(io_error("position query"))?;
        sink.write_all(&header).map_err(io_error("header write"))?;
        sink.write_all(&glyph_bytes)
            .map_err(io_error("glyph table write"))?;
        let zeros = [0u8; IO_CHUNK];
        let mut remaining = index_length;
        while remaining > 0 {
            cancelled()?;
            let chunk = remaining.min(IO_CHUNK as u64) as usize;
            sink.write_all(&zeros[..chunk])
                .map_err(io_error("index reservation write"))?;
            remaining -= chunk as u64;
        }
        Ok(Self {
            sink,
            start,
            config,
            header,
            glyph_bytes,
            glyph_table_id,
            index_offset,
            next_payload,
            raw_length,
            raw,
            entries,
            failed: false,
            _permit: permit,
        })
    }

    /// Returns the number of frames written so far.
    #[must_use]
    pub fn frames_written(&self) -> u64 {
        self.entries.len() as u64
    }

    /// Writes one frame, checking its identity, shape and glyph references first.
    pub fn push_frame(&mut self, frame: &AsciiFrame) -> Result<(), ClipWriteError> {
        if frame.glyph_table_id() != self.glyph_table_id {
            return Err(ClipWriteError::GlyphTableMismatch);
        }
        self.push_cells(frame.cells())
    }

    /// Writes one frame given as row-major cells.
    ///
    /// Shape and every glyph index are validated before any byte of the frame is written. After
    /// any error other than a validation refusal the writer is poisoned and `finish` fails.
    pub fn push_cells(&mut self, cells: &[AsciiCell]) -> Result<(), ClipWriteError> {
        if self.failed {
            return Err(ClipWriteError::Failed);
        }
        match self.push_cells_inner(cells) {
            Ok(()) => Ok(()),
            Err(
                error @ (ClipWriteError::FrameShapeMismatch { .. }
                | ClipWriteError::GlyphIndexOutOfRange { .. }
                | ClipWriteError::TooManyFrames { .. }),
            ) => Err(error),
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    fn check_cancelled(&self) -> Result<(), ClipWriteError> {
        if self.config.limits.cancellation.is_cancelled() {
            Err(ClipWriteError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn push_cells_inner(&mut self, cells: &[AsciiCell]) -> Result<(), ClipWriteError> {
        self.check_cancelled()?;
        let frame = self.entries.len() as u64;
        if frame >= self.config.frame_count {
            return Err(ClipWriteError::TooManyFrames {
                declared: self.config.frame_count,
            });
        }
        let expected = u64::from(self.config.columns) * u64::from(self.config.rows);
        if cells.len() as u64 != expected {
            return Err(ClipWriteError::FrameShapeMismatch {
                expected,
                actual: cells.len() as u64,
            });
        }
        let glyph_count = self.config.glyphs.len() as u32;
        for (position, cell) in cells.iter().enumerate() {
            if cell.glyph() >= glyph_count {
                return Err(ClipWriteError::GlyphIndexOutOfRange {
                    frame,
                    cell: position as u64,
                    glyph: cell.glyph(),
                    glyph_count,
                });
            }
        }
        for (slot, cell) in self.raw.as_chunks_mut::<CELL_LEN>().0.iter_mut().zip(cells) {
            slot[0..4].copy_from_slice(&cell.glyph().to_le_bytes());
            slot[4..8].copy_from_slice(&cell.fg_srgba8());
            slot[8..12].copy_from_slice(&cell.bg_srgba8());
        }
        let pts_us = self.config.frame_rate.pts_us(frame)?;
        let duration_us = self.config.frame_rate.duration_us(frame)?;

        let cancellation = Arc::clone(&self.config.limits.cancellation);
        let mut poll = |_: ParsePhase| {
            if cancellation.is_cancelled() {
                Err(ClipReadError::Cancelled)
            } else {
                Ok(())
            }
        };
        let (codec, crc, stored_length) = match self.config.codec {
            ClipWriteCodec::Raw => {
                let crc = crc32(&self.raw, &mut poll).map_err(|_| ClipWriteError::Cancelled)?;
                self.check_cancelled()?;
                self.sink
                    .write_all(&self.raw)
                    .map_err(io_error("frame write"))?;
                (0u8, crc, self.raw_length as u64)
            }
            ClipWriteCodec::Zstd => {
                #[cfg(feature = "clip-zstd")]
                {
                    let stored = ruzstd::encoding::compress_to_vec(
                        &self.raw[..],
                        ruzstd::encoding::CompressionLevel::Fastest,
                    );
                    let maximum = max_stored(self.raw_length) as u64;
                    if stored.len() as u64 > maximum {
                        return Err(ClipWriteError::StoredLengthExceeded {
                            frame,
                            stored: stored.len() as u64,
                            maximum,
                        });
                    }
                    let crc = crc32(&stored, &mut poll).map_err(|_| ClipWriteError::Cancelled)?;
                    self.check_cancelled()?;
                    self.sink
                        .write_all(&stored)
                        .map_err(io_error("frame write"))?;
                    (1u8, crc, stored.len() as u64)
                }
                #[cfg(not(feature = "clip-zstd"))]
                {
                    return Err(ClipWriteError::ZstdNotAvailable);
                }
            }
        };
        let entry = WrittenEntry {
            pts_us,
            duration_us,
            payload_offset: self.next_payload,
            stored_length: u32::try_from(stored_length)
                .map_err(|_| ClipWriteError::LengthOverflow)?,
            raw_length: u32::try_from(self.raw_length)
                .map_err(|_| ClipWriteError::LengthOverflow)?,
            codec,
            crc32: crc,
        };
        self.next_payload = self
            .next_payload
            .checked_add(stored_length)
            .ok_or(ClipWriteError::LengthOverflow)?;
        self.entries.push(entry);
        Ok(())
    }

    /// Writes the index, flushes, reads the whole image back for verification and returns the
    /// receipt. Fails (with no receipt) unless exactly the declared frames were pushed.
    pub fn finish(mut self) -> Result<ClipWriteReceipt, ClipWriteError> {
        if self.failed {
            return Err(ClipWriteError::Failed);
        }
        self.check_cancelled()?;
        let declared = self.config.frame_count;
        let written = self.entries.len() as u64;
        if written != declared {
            return Err(ClipWriteError::IncompleteClip { declared, written });
        }
        self.sink
            .seek(SeekFrom::Start(self.start + self.index_offset))
            .map_err(io_error("index seek"))?;
        let mut chunk = Vec::new();
        chunk
            .try_reserve_exact(IO_CHUNK)
            .map_err(|_| ClipWriteError::AllocationFailed)?;
        for entries in self.entries.chunks(IO_CHUNK / FRAME_INDEX_ENTRY_LEN) {
            chunk.clear();
            for entry in entries {
                chunk.extend_from_slice(&entry.to_bytes());
            }
            self.sink
                .write_all(&chunk)
                .map_err(io_error("index write"))?;
        }
        self.sink.flush().map_err(io_error("flush"))?;
        let sha256 = self.verify_readback()?;
        self.check_cancelled()?;
        Ok(ClipWriteReceipt {
            total_bytes: self.next_payload,
            frame_count: declared,
            sha256,
            glyph_table_id: self.glyph_table_id,
            glyphs: self.config.glyphs.clone(),
            font_identity: self.config.font_identity.clone(),
            columns: self.config.columns,
            rows: self.config.rows,
            codec: self.config.codec,
        })
    }

    /// Reads the image back through bounded scratch: header, glyph table, index and every payload
    /// CRC must match what was written, and the sink must end exactly at the expected length.
    fn verify_readback(&mut self) -> Result<[u8; 32], ClipWriteError> {
        let fail = |reason| ClipWriteError::VerificationFailed { reason };
        self.sink
            .seek(SeekFrom::Start(self.start))
            .map_err(io_error("verification seek"))?;
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; IO_CHUNK];
        read_expected(
            &mut self.sink,
            &mut buffer,
            &mut hasher,
            &mut self.header.iter().copied(),
            HEADER_LEN as u64,
            "header differs",
        )?;
        read_expected(
            &mut self.sink,
            &mut buffer,
            &mut hasher,
            &mut self.glyph_bytes.iter().copied(),
            self.glyph_bytes.len() as u64,
            "glyph table differs",
        )?;
        let mut index_bytes = self.entries.iter().flat_map(|entry| entry.to_bytes());
        read_expected(
            &mut self.sink,
            &mut buffer,
            &mut hasher,
            &mut index_bytes,
            self.entries.len() as u64 * FRAME_INDEX_ENTRY_LEN as u64,
            "frame index differs",
        )?;
        for entry in &self.entries {
            if self.config.limits.cancellation.is_cancelled() {
                return Err(ClipWriteError::Cancelled);
            }
            let mut crc = !0u32;
            let mut remaining = u64::from(entry.stored_length);
            while remaining > 0 {
                let take = remaining.min(IO_CHUNK as u64) as usize;
                self.sink
                    .read_exact(&mut buffer[..take])
                    .map_err(io_error("verification read"))?;
                hasher.update(&buffer[..take]);
                for byte in &buffer[..take] {
                    crc ^= u32::from(*byte);
                    for _ in 0..8 {
                        let mask = 0u32.wrapping_sub(crc & 1);
                        crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                    }
                }
                remaining -= take as u64;
            }
            if !crc != entry.crc32 {
                return Err(fail("payload checksum differs"));
            }
        }
        let end = self
            .sink
            .seek(SeekFrom::End(0))
            .map_err(io_error("verification seek"))?;
        if end.checked_sub(self.start) != Some(self.next_payload) {
            return Err(fail("image length differs"));
        }
        Ok(hasher.finalize().into())
    }
}

/// Reader-compatible bound on a zstd stored length for `raw_length` decoded bytes.
fn max_stored(raw_length: usize) -> usize {
    raw_length + raw_length / 128 + 1024
}

fn read_expected<R: Read>(
    sink: &mut R,
    buffer: &mut [u8; IO_CHUNK],
    hasher: &mut Sha256,
    expected: &mut dyn Iterator<Item = u8>,
    length: u64,
    reason: &'static str,
) -> Result<(), ClipWriteError> {
    let mut remaining = length;
    while remaining > 0 {
        let take = remaining.min(IO_CHUNK as u64) as usize;
        sink.read_exact(&mut buffer[..take])
            .map_err(io_error("verification read"))?;
        hasher.update(&buffer[..take]);
        for byte in &buffer[..take] {
            if expected.next() != Some(*byte) {
                return Err(ClipWriteError::VerificationFailed { reason });
            }
        }
        remaining -= take as u64;
    }
    Ok(())
}
