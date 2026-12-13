use std::{
    io::{ErrorKind, SeekFrom},
    sync::Arc,
};

use ascii_core::{BudgetKind, CancellationToken, Error, RasterOrientation, UnsupportedReason};

use super::process::{Snapshot, SnapshotBuilder, page_bytes};
use super::{
    INVALID_DATA, RASTER_LIMIT, VideoCodec, VideoDecodeLimits, VideoStreamMetadata, VideoTimeBase,
    WORK_LIMIT, charge, check_cancel,
};
use crate::{ReadSeek, resources::MemoryPermit};

pub(super) const FILE_HEADER: usize = 32;
const PACKET_HEADER: usize = 12;
const READ_CHUNK: usize = 4096;
const TOO_LARGE: Error = Error::BudgetExceeded(BudgetKind::EncodedBytes);
const UNSUPPORTED: Error = Error::Unsupported(UnsupportedReason::UnsupportedFormat);

pub(super) struct IvpInput {
    pub(super) snapshot: Snapshot,
    pub(super) metadata: VideoStreamMetadata,
    pub(super) permit: Arc<MemoryPermit>,
}

#[derive(Clone, Copy)]
pub(super) struct Record {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) size: usize,
    pub(super) pts: i64,
    pub(super) work: u64,
}

impl IvpInput {
    pub(super) fn snapshot(
        source: &mut dyn ReadSeek,
        limits: &VideoDecodeLimits,
        work_left: &mut u64,
        cancel: &CancellationToken,
    ) -> Result<Self, Error> {
        let start = seek(source, SeekFrom::Current(0), cancel)?;
        let end = seek(source, SeekFrom::End(0), cancel)?;
        if seek(source, SeekFrom::Start(start), cancel)? != start {
            return Err(INVALID_DATA);
        }
        let len = end.checked_sub(start).ok_or(INVALID_DATA)?;
        if len > limits.decode.max_encoded_bytes || len > i64::MAX as u64 {
            return Err(TOO_LARGE);
        }
        charge(work_left, len)?;
        let len = usize::try_from(len).map_err(|_| Error::SizeOverflow)?;
        charge(work_left, 1)?;
        let mut header = [0; FILE_HEADER];
        let read_len = len.min(FILE_HEADER);
        read_exact(source, &mut header[..read_len], cancel)?;
        let metadata = header_metadata(
            &header[..read_len],
            limits.decode.max_width,
            limits.decode.max_height,
        )?;
        let charged = page_bytes(len as u64)?;
        local_memory(limits, charged, output_bytes(metadata)?)?;
        let permit = limits.decode.resources.try_reserve_memory(charged)?;
        let mut building = SnapshotBuilder::new(len)?;
        let bytes = building.bytes();
        bytes[..FILE_HEADER].copy_from_slice(&header);
        read_exact(source, &mut bytes[FILE_HEADER..], cancel)?;
        let mut snapshot = Self {
            snapshot: building.publish()?,
            metadata,
            permit: Arc::new(permit),
        };
        let first = snapshot.record(FILE_HEADER)?.ok_or(INVALID_DATA)?;
        snapshot.metadata.first_packet_pts = first.pts;
        let mut offset = FILE_HEADER;
        while let Some(record) = snapshot.record(offset)? {
            if record.size > limits.max_packet_bytes as usize {
                return Err(TOO_LARGE);
            }
            check_cancel(cancel)?;
            charge(work_left, 1)?;
            if snapshot.metadata.packet_count == limits.max_packets {
                return Err(WORK_LIMIT);
            }
            snapshot.metadata.packet_count += 1;
            offset = record.end;
        }
        // FFmpeg uses the declared packet count as a duration guess. We count actual
        // records, neither trusting that field nor presenting it as a stream duration.
        Ok(snapshot)
    }

    pub(super) fn record(&self, start: usize) -> Result<Option<Record>, Error> {
        record(
            self.snapshot.bytes(),
            self.metadata.codec,
            pixel_count(self.metadata),
            start,
        )
    }
}

pub(super) fn record(
    bytes: &[u8],
    codec: VideoCodec,
    pixels: u64,
    start: usize,
) -> Result<Option<Record>, Error> {
    if start == bytes.len() {
        return Ok(None);
    }
    let payload = start
        .checked_add(PACKET_HEADER)
        .ok_or(Error::SizeOverflow)?;
    let header = bytes.get(start..payload).ok_or(INVALID_DATA)?;
    let size = le32(header, 0) as usize;
    if size == 0 || size > i32::MAX as usize - 64 {
        return Err(INVALID_DATA);
    }
    let end = payload.checked_add(size).ok_or(Error::SizeOverflow)?;
    let packet = bytes.get(payload..end).ok_or(INVALID_DATA)?;
    let pts = i64::from_le_bytes(header[4..].try_into().map_err(|_| INVALID_DATA)?);
    // IVF timestamps are unsigned; an out-of-range value is not a negative PTS.
    if pts < 0 {
        return Err(INVALID_DATA);
    }
    let count = match codec {
        VideoCodec::Vp8 => 1,
        VideoCodec::Vp9 => superframe_count(packet)?,
    };
    let work = (size as u64)
        .checked_add(pixels * count)
        .ok_or(Error::SizeOverflow)?;
    Ok(Some(Record {
        start,
        end,
        size,
        pts,
        work,
    }))
}

pub(super) fn pixel_count(metadata: VideoStreamMetadata) -> u64 {
    u64::from(metadata.width) * u64::from(metadata.height)
}

pub(super) fn output_bytes(metadata: VideoStreamMetadata) -> Result<u64, Error> {
    pixel_count(metadata)
        .checked_mul(3)
        .ok_or(Error::SizeOverflow)
}

pub(super) fn local_memory(
    limits: &VideoDecodeLimits,
    snapshot: u64,
    current_output: u64,
) -> Result<(), Error> {
    let total = snapshot
        .checked_add(super::native::worker_bytes(limits)?)
        .and_then(|value| value.checked_add(current_output))
        .ok_or(Error::SizeOverflow)?;
    if total > limits.decode.budget.max_raster_bytes() {
        return Err(RASTER_LIMIT);
    }
    Ok(())
}

pub(super) fn zeroed(size: usize) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| Error::AllocationFailed)?;
    bytes.resize(size, 0);
    Ok(bytes)
}

pub(super) fn header_metadata(
    header: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<VideoStreamMetadata, Error> {
    if !header.starts_with(b"DKIF") {
        if is_external_reference(header) {
            return Err(Error::PermissionDenied);
        }
        return Err(if header.is_empty() || b"DKIF".starts_with(header) {
            INVALID_DATA
        } else {
            UNSUPPORTED
        });
    }
    if header.len() < FILE_HEADER {
        return Err(INVALID_DATA);
    }
    if le16(header, 4) != 0 || usize::from(le16(header, 6)) != FILE_HEADER {
        return Err(UNSUPPORTED);
    }
    let codec = match &header[8..12] {
        b"VP80" => VideoCodec::Vp8,
        b"VP90" => VideoCodec::Vp9,
        _ => return Err(UNSUPPORTED),
    };
    let width = u32::from(le16(header, 12));
    let height = u32::from(le16(header, 14));
    let rate = le32(header, 16);
    let scale = le32(header, 20);
    if width == 0 || height == 0 || rate == 0 || scale == 0 {
        return Err(INVALID_DATA);
    }
    if width > max_width || height > max_height {
        return Err(RASTER_LIMIT);
    }
    // FFmpeg's IVF demuxer stores these fields in signed C ints before reduction.
    if rate > i32::MAX as u32 || scale > i32::MAX as u32 {
        return Err(UNSUPPORTED);
    }
    let gcd = gcd(rate, scale);
    Ok(VideoStreamMetadata {
        codec,
        width,
        height,
        time_base: VideoTimeBase {
            numerator: scale / gcd,
            denominator: rate / gcd,
        },
        first_packet_pts: 0,
        packet_count: 0,
        orientation: RasterOrientation::TopDown,
    })
}

// Classification only. Any unrecognized content is unsupported and is never passed to
// FFmpeg. Do not use the recognizer as the confinement boundary or follow these references.
fn is_external_reference(mut bytes: &[u8]) -> bool {
    if let Some(rest) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        bytes = rest;
    }
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    let prefix = |p: &[u8]| {
        bytes
            .get(..p.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(p))
    };
    if [
        b"#EXTM3U".as_slice(),
        b"ffconcat",
        b"[playlist]",
        b"<MPD",
        b"<?xml",
        b"<asx",
        b"<smil",
    ]
    .into_iter()
    .any(prefix)
        || bytes.starts_with(b"../")
        || bytes.starts_with(b"..\\")
        || bytes.starts_with(b"//")
        || bytes.starts_with(b"\\\\")
    {
        return true;
    }
    let first_line = bytes
        .split(|&b| b == b'\n' || b == b'\r')
        .next()
        .unwrap_or_default();
    // A bare ASCII protocol alias, including file:, http:, concat: and Windows drive paths.
    let scheme_end = first_line.iter().position(|&b| b == b':');
    scheme_end.is_some_and(|end| {
        end > 0
            && first_line[0].is_ascii_alphabetic()
            && first_line[..end]
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
    })
}

fn superframe_count(packet: &[u8]) -> Result<u64, Error> {
    let marker = *packet.last().ok_or(INVALID_DATA)?;
    if marker & 0xe0 != 0xc0 {
        return Ok(1);
    }
    let count = usize::from(marker & 7) + 1;
    let bytes_per_size = usize::from((marker >> 3) & 3) + 1;
    let Some(index_start) = packet.len().checked_sub(2 + count * bytes_per_size) else {
        return Ok(1);
    };
    if packet[index_start] != marker {
        // FFmpeg treats an unpaired marker at the last byte as ordinary payload.
        return Ok(1);
    }
    let mut total = 0_usize;
    for bytes in packet[index_start + 1..packet.len() - 1].chunks_exact(bytes_per_size) {
        let mut buf = [0; 4];
        buf[..bytes_per_size].copy_from_slice(bytes);
        let size = u32::from_le_bytes(buf) as usize;
        if size == 0 {
            return Err(INVALID_DATA);
        }
        total = total.checked_add(size).ok_or(Error::SizeOverflow)?;
    }
    if total != index_start {
        return Err(INVALID_DATA);
    }
    Ok(count as u64)
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn io_error(err: std::io::Error) -> Error {
    match err.kind() {
        ErrorKind::PermissionDenied => Error::PermissionDenied,
        ErrorKind::NotFound => Error::MissingAsset,
        _ => INVALID_DATA,
    }
}

fn seek(
    source: &mut dyn ReadSeek,
    from: SeekFrom,
    cancel: &CancellationToken,
) -> Result<u64, Error> {
    check_cancel(cancel)?;
    let result = source.seek(from);
    check_cancel(cancel)?;
    result.map_err(io_error)
}

fn read_exact(
    source: &mut dyn ReadSeek,
    mut output: &mut [u8],
    cancel: &CancellationToken,
) -> Result<(), Error> {
    while !output.is_empty() {
        check_cancel(cancel)?;
        let count = output.len().min(READ_CHUNK);
        let result = source.read(&mut output[..count]);
        check_cancel(cancel)?;
        // A broken safe Read impl can return a count greater than its supplied slice.
        let actual = result.map_err(io_error)?;
        if actual == 0 || actual > count {
            return Err(INVALID_DATA);
        }
        output = &mut output[actual..];
    }
    Ok(())
}
