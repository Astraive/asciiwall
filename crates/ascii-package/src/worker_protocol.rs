//! Wire format between the controller and a resource-worker process (PKG-007).
//!
//! The controller hands one approved resource to a separate worker process on its standard
//! input and reads one typed reply from its standard output. The format is fixed-width,
//! little-endian and versioned; both sides parse it strictly (exact lengths, known tags, no
//! trailing bytes) so a compromised worker can only produce one of the typed replies, which
//! the orchestrator then re-validates independently ([`crate::validate_resources`]).
//!
//! The request carries no package path, file name or label: only the content kind, the roles,
//! the budgets and the bytes. [`serve_resource_request`] is the code the worker executable runs;
//! it decodes with [`InProcessDecoder`] inside the worker process and never opens a file.

use std::io::{self, Read, Write};
use std::time::Duration;

use crate::{
    ClipReport, ContentKind, FontReport, InProcessDecoder, RasterReport, Rejection, ResourceLimits,
    ResourceRole, ResourceWorker, VideoReport, WorkerFailure, WorkerReply, WorkerRequest,
};

const REQUEST_MAGIC: [u8; 4] = *b"AWRQ";
const REPLY_MAGIC: [u8; 4] = *b"AWRP";
/// Protocol version spoken by this build.
pub const WORKER_PROTOCOL_VERSION: u16 = 1;
/// Largest resource a worker accepts in one request.
pub const MAX_WORKER_INPUT_BYTES: u64 = 512 * 1024 * 1024;
/// Largest reply a controller reads before treating the worker as malformed.
pub const MAX_WORKER_REPLY_BYTES: usize = 64;
const MAX_ROLES: usize = 8;
/// Fixed request header: magic, version, kind, role count, 8 role slots, 9 limits, payload length.
const REQUEST_HEADER_BYTES: usize = 4 + 2 + 1 + 1 + MAX_ROLES + 9 * 8 + 8;

/// Exit status of [`serve_resource_request`], used as the worker process exit code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServeExit {
    /// A typed reply was written.
    Replied = 0,
    /// The request was malformed; nothing was decoded.
    BadRequest = 64,
    /// The reply could not be written.
    OutputFailed = 74,
}

/// Why a frame failed to parse.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProtocolError {
    Truncated,
    BadMagic,
    UnsupportedVersion,
    UnknownTag,
    TooLarge,
    TrailingBytes,
}

fn kind_code(kind: ContentKind) -> Option<u8> {
    Some(match kind {
        ContentKind::Png => 1,
        ContentKind::Jpeg => 2,
        ContentKind::WebM => 3,
        ContentKind::Ttf => 4,
        ContentKind::AsciiClip => 5,
        _ => return None,
    })
}

fn kind_from(code: u8) -> Result<ContentKind, ProtocolError> {
    Ok(match code {
        1 => ContentKind::Png,
        2 => ContentKind::Jpeg,
        3 => ContentKind::WebM,
        4 => ContentKind::Ttf,
        5 => ContentKind::AsciiClip,
        _ => return Err(ProtocolError::UnknownTag),
    })
}

const fn role_code(role: ResourceRole) -> u8 {
    match role {
        ResourceRole::Source => 1,
        ResourceRole::SceneImage => 2,
        ResourceRole::SceneVideo => 3,
        ResourceRole::Preview => 4,
        ResourceRole::Fallback => 5,
        ResourceRole::Font => 6,
        ResourceRole::Declared => 7,
    }
}

fn role_from(code: u8) -> Result<ResourceRole, ProtocolError> {
    Ok(match code {
        1 => ResourceRole::Source,
        2 => ResourceRole::SceneImage,
        3 => ResourceRole::SceneVideo,
        4 => ResourceRole::Preview,
        5 => ResourceRole::Fallback,
        6 => ResourceRole::Font,
        7 => ResourceRole::Declared,
        _ => return Err(ProtocolError::UnknownTag),
    })
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Encodes the request header (everything but the payload bytes). The caller writes the header
/// followed by `request.bytes`.
///
/// # Errors
///
/// [`ProtocolError::UnknownTag`] for a content kind no worker decodes and
/// [`ProtocolError::TooLarge`] for more than eight roles or an oversized payload.
pub fn encode_request_header(request: &WorkerRequest) -> Result<Vec<u8>, ProtocolError> {
    let kind = kind_code(request.kind).ok_or(ProtocolError::UnknownTag)?;
    if request.roles.len() > MAX_ROLES || request.bytes.len() as u64 > MAX_WORKER_INPUT_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    let mut out = Vec::with_capacity(REQUEST_HEADER_BYTES);
    out.extend_from_slice(&REQUEST_MAGIC);
    out.extend_from_slice(&WORKER_PROTOCOL_VERSION.to_le_bytes());
    out.push(kind);
    out.push(u8::try_from(request.roles.len()).map_err(|_| ProtocolError::TooLarge)?);
    let mut roles = [0_u8; MAX_ROLES];
    for (slot, role) in roles.iter_mut().zip(&request.roles) {
        *slot = role_code(*role);
    }
    out.extend_from_slice(&roles);
    let limits = &request.limits;
    for value in [
        limits.max_image_pixels,
        limits.max_image_bytes,
        limits.max_animation_bytes,
        u64::from(limits.max_animation_frames),
        duration_ms(limits.max_animation_duration),
        limits.max_font_bytes,
        limits.max_font_raster_bytes,
        limits.aggregate_decoded_bytes,
        limits.aggregate_input_bytes,
    ] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(&(request.bytes.len() as u64).to_le_bytes());
    debug_assert_eq!(out.len(), REQUEST_HEADER_BYTES);
    Ok(out)
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    let mut word = [0_u8; 8];
    word.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(word)
}

/// A parsed request header.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestHeader {
    pub kind: ContentKind,
    pub roles: Vec<ResourceRole>,
    pub limits: ResourceLimits,
    pub payload_bytes: u64,
}

/// Parses a request header strictly.
///
/// # Errors
///
/// A [`ProtocolError`] for a short, foreign, newer, unknown or oversized header.
pub fn decode_request_header(bytes: &[u8]) -> Result<RequestHeader, ProtocolError> {
    if bytes.len() < REQUEST_HEADER_BYTES {
        return Err(ProtocolError::Truncated);
    }
    if bytes.len() > REQUEST_HEADER_BYTES {
        return Err(ProtocolError::TrailingBytes);
    }
    if bytes[..4] != REQUEST_MAGIC {
        return Err(ProtocolError::BadMagic);
    }
    if u16_at(bytes, 4) != WORKER_PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion);
    }
    let kind = kind_from(bytes[6])?;
    let count = usize::from(bytes[7]);
    if count > MAX_ROLES {
        return Err(ProtocolError::TooLarge);
    }
    let slots = &bytes[8..8 + MAX_ROLES];
    let mut roles = Vec::with_capacity(count);
    for (index, code) in slots.iter().enumerate() {
        if index < count {
            roles.push(role_from(*code)?);
        } else if *code != 0 {
            return Err(ProtocolError::UnknownTag);
        }
    }
    let mut at = 8 + MAX_ROLES;
    let mut next = || {
        let value = u64_at(bytes, at);
        at += 8;
        value
    };
    let limits = ResourceLimits {
        max_image_pixels: next(),
        max_image_bytes: next(),
        max_animation_bytes: next(),
        max_animation_frames: u32::try_from(next()).map_err(|_| ProtocolError::TooLarge)?,
        max_animation_duration: Duration::from_millis(next()),
        max_font_bytes: next(),
        max_font_raster_bytes: next(),
        aggregate_decoded_bytes: next(),
        aggregate_input_bytes: next(),
    };
    let payload_bytes = next();
    if payload_bytes > MAX_WORKER_INPUT_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    Ok(RequestHeader {
        kind,
        roles,
        limits,
        payload_bytes,
    })
}

const fn rejection_code(rejection: Rejection) -> u8 {
    match rejection {
        Rejection::Malformed => 1,
        Rejection::BudgetExceeded => 2,
        Rejection::Unsupported => 3,
        Rejection::Animated => 4,
        Rejection::NestedReference => 5,
    }
}

fn rejection_from(code: u8) -> Result<Rejection, ProtocolError> {
    Ok(match code {
        1 => Rejection::Malformed,
        2 => Rejection::BudgetExceeded,
        3 => Rejection::Unsupported,
        4 => Rejection::Animated,
        5 => Rejection::NestedReference,
        _ => return Err(ProtocolError::UnknownTag),
    })
}

/// Encodes one worker outcome. Process-level failures (crash, timeout, malformed reply) are
/// controller observations and are never encoded; they map to [`WorkerFailure::Unavailable`].
#[must_use]
pub fn encode_reply(reply: &Result<WorkerReply, WorkerFailure>) -> Vec<u8> {
    let mut out = Vec::with_capacity(MAX_WORKER_REPLY_BYTES);
    out.extend_from_slice(&REPLY_MAGIC);
    out.extend_from_slice(&WORKER_PROTOCOL_VERSION.to_le_bytes());
    match reply {
        Ok(WorkerReply::Raster(report)) => {
            out.extend_from_slice(&[0, 1]);
            out.extend_from_slice(&report.width.to_le_bytes());
            out.extend_from_slice(&report.height.to_le_bytes());
            out.extend_from_slice(&report.row_stride.to_le_bytes());
            out.push(report.bytes_per_pixel);
            out.extend_from_slice(&report.buffer_bytes.to_le_bytes());
            out.extend_from_slice(&report.frames.to_le_bytes());
            out.extend_from_slice(&report.total_duration_ms.to_le_bytes());
        }
        Ok(WorkerReply::Font(report)) => {
            out.extend_from_slice(&[0, 2]);
            out.extend_from_slice(&report.glyph_count.to_le_bytes());
            out.extend_from_slice(&report.units_per_em.to_le_bytes());
            out.extend_from_slice(&report.raster_bytes.to_le_bytes());
        }
        Ok(WorkerReply::Clip(report)) => {
            out.extend_from_slice(&[0, 3]);
            out.extend_from_slice(&report.columns.to_le_bytes());
            out.extend_from_slice(&report.rows.to_le_bytes());
            out.extend_from_slice(&report.frames.to_le_bytes());
            out.extend_from_slice(&report.decoded_bytes.to_le_bytes());
        }
        Ok(WorkerReply::Video(report)) => {
            out.extend_from_slice(&[0, 4]);
            out.extend_from_slice(&report.width.to_le_bytes());
            out.extend_from_slice(&report.height.to_le_bytes());
            out.extend_from_slice(&report.duration_ms.to_le_bytes());
            out.extend_from_slice(&report.external_references.to_le_bytes());
        }
        Err(WorkerFailure::Rejected(rejection)) => {
            out.extend_from_slice(&[1, rejection_code(*rejection)]);
        }
        Err(_) => out.extend_from_slice(&[2, 0]),
    }
    debug_assert!(out.len() <= MAX_WORKER_REPLY_BYTES);
    out
}

/// Parses a worker reply strictly: exact length per tag, no trailing bytes.
///
/// # Errors
///
/// A [`ProtocolError`] for anything but one well-formed reply.
pub fn decode_reply(bytes: &[u8]) -> Result<Result<WorkerReply, WorkerFailure>, ProtocolError> {
    if bytes.len() > MAX_WORKER_REPLY_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    if bytes.len() < 8 {
        return Err(ProtocolError::Truncated);
    }
    if bytes[..4] != REPLY_MAGIC {
        return Err(ProtocolError::BadMagic);
    }
    if u16_at(bytes, 4) != WORKER_PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion);
    }
    let body = &bytes[8..];
    let exact = |len: usize| -> Result<(), ProtocolError> {
        match body.len().cmp(&len) {
            std::cmp::Ordering::Less => Err(ProtocolError::Truncated),
            std::cmp::Ordering::Greater => Err(ProtocolError::TrailingBytes),
            std::cmp::Ordering::Equal => Ok(()),
        }
    };
    match (bytes[6], bytes[7]) {
        (0, 1) => {
            exact(4 + 4 + 8 + 1 + 8 + 4 + 8)?;
            Ok(Ok(WorkerReply::Raster(RasterReport {
                width: u32_at(body, 0),
                height: u32_at(body, 4),
                row_stride: u64_at(body, 8),
                bytes_per_pixel: body[16],
                buffer_bytes: u64_at(body, 17),
                frames: u32_at(body, 25),
                total_duration_ms: u64_at(body, 29),
            })))
        }
        (0, 2) => {
            exact(4 + 4 + 8)?;
            Ok(Ok(WorkerReply::Font(FontReport {
                glyph_count: u32_at(body, 0),
                units_per_em: u32_at(body, 4),
                raster_bytes: u64_at(body, 8),
            })))
        }
        (0, 3) => {
            exact(4 + 4 + 8 + 8)?;
            Ok(Ok(WorkerReply::Clip(ClipReport {
                columns: u32_at(body, 0),
                rows: u32_at(body, 4),
                frames: u64_at(body, 8),
                decoded_bytes: u64_at(body, 16),
            })))
        }
        (0, 4) => {
            exact(4 + 4 + 8 + 4)?;
            Ok(Ok(WorkerReply::Video(VideoReport {
                width: u32_at(body, 0),
                height: u32_at(body, 4),
                duration_ms: u64_at(body, 8),
                external_references: u32_at(body, 16),
            })))
        }
        (1, code) => {
            exact(0)?;
            Ok(Err(WorkerFailure::Rejected(rejection_from(code)?)))
        }
        (2, 0) => {
            exact(0)?;
            Ok(Err(WorkerFailure::Unavailable))
        }
        _ => Err(ProtocolError::UnknownTag),
    }
}

/// Reads exactly `len` bytes, growing the buffer in bounded steps so a lying length cannot
/// force one huge up-front allocation.
fn read_payload(input: &mut impl Read, len: u64) -> io::Result<Vec<u8>> {
    const STEP: usize = 1024 * 1024;
    let len = usize::try_from(len).map_err(|_| io::ErrorKind::InvalidData)?;
    let mut out = Vec::with_capacity(len.min(STEP));
    let mut chunk = vec![0_u8; STEP.min(len.max(1))];
    while out.len() < len {
        let want = (len - out.len()).min(chunk.len());
        let read = input.read(&mut chunk[..want])?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        out.extend_from_slice(&chunk[..read]);
    }
    Ok(out)
}

/// The worker side: reads one request from `input`, validates the resource with the bounded
/// in-process decoders (inside this worker process), and writes one reply to `output`.
pub fn serve_resource_request(input: &mut impl Read, output: &mut impl Write) -> ServeExit {
    let mut header = [0_u8; REQUEST_HEADER_BYTES];
    if input.read_exact(&mut header).is_err() {
        return ServeExit::BadRequest;
    }
    let Ok(parsed) = decode_request_header(&header) else {
        return ServeExit::BadRequest;
    };
    let Ok(bytes) = read_payload(input, parsed.payload_bytes) else {
        return ServeExit::BadRequest;
    };
    // The request must end exactly here.
    let mut probe = [0_u8; 1];
    if !matches!(input.read(&mut probe), Ok(0)) {
        return ServeExit::BadRequest;
    }
    let request = WorkerRequest {
        label: String::new(),
        kind: parsed.kind,
        roles: parsed.roles,
        bytes,
        limits: parsed.limits,
        cancel: crate::CancelToken::new(),
    };
    let reply = InProcessDecoder::new().validate(&request);
    if output
        .write_all(&encode_reply(&reply))
        .and_then(|()| output.flush())
        .is_err()
    {
        return ServeExit::OutputFailed;
    }
    ServeExit::Replied
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(kind: ContentKind, roles: Vec<ResourceRole>, bytes: Vec<u8>) -> WorkerRequest {
        WorkerRequest {
            label: "$.assets[0]".into(),
            kind,
            roles,
            bytes,
            limits: ResourceLimits::default(),
            cancel: crate::CancelToken::new(),
        }
    }

    #[test]
    fn request_header_round_trips_without_any_label() {
        let original = request(
            ContentKind::Ttf,
            vec![ResourceRole::Font, ResourceRole::Declared],
            vec![1, 2, 3],
        );
        let header = encode_request_header(&original).unwrap();
        assert_eq!(header.len(), REQUEST_HEADER_BYTES);
        assert!(
            !header.windows(6).any(|window| window == b"assets"),
            "no package label crosses the boundary"
        );
        let parsed = decode_request_header(&header).unwrap();
        assert_eq!(parsed.kind, ContentKind::Ttf);
        assert_eq!(parsed.roles, original.roles);
        assert_eq!(parsed.limits, original.limits);
        assert_eq!(parsed.payload_bytes, 3);
    }

    #[test]
    fn hostile_request_headers_are_refused() {
        let good = encode_request_header(&request(ContentKind::Png, vec![], vec![])).unwrap();
        assert_eq!(
            decode_request_header(&good[..10]),
            Err(ProtocolError::Truncated)
        );
        let mut bad = good.clone();
        bad[0] = b'X';
        assert_eq!(decode_request_header(&bad), Err(ProtocolError::BadMagic));
        let mut bad = good.clone();
        bad[4] = 9;
        assert_eq!(
            decode_request_header(&bad),
            Err(ProtocolError::UnsupportedVersion)
        );
        let mut bad = good.clone();
        bad[6] = 6; // Json is never sent to a worker.
        assert_eq!(decode_request_header(&bad), Err(ProtocolError::UnknownTag));
        let mut bad = good.clone();
        bad[7] = 9;
        assert_eq!(decode_request_header(&bad), Err(ProtocolError::TooLarge));
        let mut bad = good.clone();
        bad[8 + 3] = 1; // A role in an unused slot.
        assert_eq!(decode_request_header(&bad), Err(ProtocolError::UnknownTag));
        let mut bad = good.clone();
        let len = bad.len();
        bad[len - 8..].copy_from_slice(&(MAX_WORKER_INPUT_BYTES + 1).to_le_bytes());
        assert_eq!(decode_request_header(&bad), Err(ProtocolError::TooLarge));
        assert_eq!(
            encode_request_header(&request(ContentKind::Json, vec![], vec![])),
            Err(ProtocolError::UnknownTag)
        );
    }

    #[test]
    fn every_reply_round_trips_and_trailing_bytes_are_malformed() {
        let replies = [
            Ok(WorkerReply::Raster(RasterReport {
                width: 640,
                height: 480,
                row_stride: 2560,
                bytes_per_pixel: 4,
                buffer_bytes: 1_228_800,
                frames: 3,
                total_duration_ms: 300,
            })),
            Ok(WorkerReply::Font(FontReport {
                glyph_count: 95,
                units_per_em: 1000,
                raster_bytes: 97_280,
            })),
            Ok(WorkerReply::Clip(ClipReport {
                columns: 80,
                rows: 24,
                frames: 10,
                decoded_bytes: 230_400,
            })),
            Ok(WorkerReply::Video(VideoReport {
                width: 1920,
                height: 1080,
                duration_ms: 5000,
                external_references: 0,
            })),
            Err(WorkerFailure::Rejected(Rejection::BudgetExceeded)),
            Err(WorkerFailure::Unavailable),
        ];
        for reply in replies {
            let bytes = encode_reply(&reply);
            assert!(bytes.len() <= MAX_WORKER_REPLY_BYTES);
            assert_eq!(decode_reply(&bytes).unwrap(), reply);
            let mut longer = bytes.clone();
            longer.push(0);
            assert_eq!(decode_reply(&longer), Err(ProtocolError::TrailingBytes));
            assert_eq!(
                decode_reply(&bytes[..bytes.len() - 1]).map(|_| ()),
                Err(ProtocolError::Truncated)
            );
        }
        let mut unknown = encode_reply(&Err(WorkerFailure::Unavailable));
        unknown[6] = 7;
        assert_eq!(decode_reply(&unknown), Err(ProtocolError::UnknownTag));
        assert_eq!(
            decode_reply(&[0_u8; MAX_WORKER_REPLY_BYTES + 1]),
            Err(ProtocolError::TooLarge)
        );
    }

    #[test]
    fn serve_validates_in_the_worker_and_refuses_malformed_requests() {
        let font = request(
            ContentKind::Ttf,
            vec![ResourceRole::Font],
            b"not a font".to_vec(),
        );
        let mut input = encode_request_header(&font).unwrap();
        input.extend_from_slice(&font.bytes);
        let mut output = Vec::new();
        assert_eq!(
            serve_resource_request(&mut input.as_slice(), &mut output),
            ServeExit::Replied
        );
        assert_eq!(
            decode_reply(&output).unwrap(),
            Err(WorkerFailure::Rejected(Rejection::Malformed))
        );

        // A short payload, a trailing byte and a foreign header decode nothing.
        let mut short = encode_request_header(&font).unwrap();
        short.extend_from_slice(&font.bytes[..4]);
        let mut trailing = input.clone();
        trailing.push(0);
        for bad in [short, trailing, b"GET / HTTP/1.1\r\n".to_vec()] {
            let mut output = Vec::new();
            assert_eq!(
                serve_resource_request(&mut bad.as_slice(), &mut output),
                ServeExit::BadRequest
            );
            assert!(output.is_empty());
        }
    }
}
