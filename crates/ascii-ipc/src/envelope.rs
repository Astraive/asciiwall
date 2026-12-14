use std::io::{self, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;

pub const PROTOCOL_VERSION: u16 = 4;
pub const MAX_CONTROL_BYTES: usize = 1 << 20;
pub const MAX_JSON_DEPTH: usize = 32;
#[cfg(windows)]
pub(crate) const MAX_RESULT_BYTES: usize = 16 << 10;

/// First control message. There is deliberately no peer ID, role, or session ID in the hello.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientHello {
    pub protocol_version: u16,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub(crate) protocol_version: u16,
    pub(crate) session_id: String,
}

impl Session {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.session_id
    }

    /// Stamps an envelope with the version and ID negotiated on the authenticated connection.
    #[must_use]
    pub fn request(
        &self,
        request_id: String,
        generation: u64,
        operation: Operation,
        expected_revision: Option<u64>,
        payload: Value,
    ) -> Envelope {
        Envelope {
            protocol_version: self.protocol_version,
            session_id: self.session_id.clone(),
            request_id,
            generation,
            operation: operation.name().into(),
            expected_revision,
            payload,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub protocol_version: u16,
    pub session_id: String,
    pub request_id: String,
    pub generation: u64,
    pub operation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    pub payload: Value,
}

/// Names understood by the protocol. Recognition is not authorization; the controller also
/// explicitly authorizes each operation and resolves its live scope before dispatch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    DisplaysList,
    WallpaperStatus,
    WallpaperApply,
    WallpaperPause,
    WallpaperResume,
    WallpaperStop,
    PackageImport,
    DesktopRefresh,
    ControllerQuit,
    JobCancel,
}

impl Operation {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::DisplaysList => "displays.list",
            Self::WallpaperStatus => "wallpaper.status",
            Self::WallpaperApply => "wallpaper.apply",
            Self::WallpaperPause => "wallpaper.pause",
            Self::WallpaperResume => "wallpaper.resume",
            Self::WallpaperStop => "wallpaper.stop",
            Self::PackageImport => "package.import",
            Self::DesktopRefresh => "desktop.refresh",
            Self::ControllerQuit => "controller.quit",
            Self::JobCancel => "job.cancel",
        }
    }

    #[cfg(windows)]
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "displays.list" => Some(Self::DisplaysList),
            "wallpaper.status" => Some(Self::WallpaperStatus),
            "wallpaper.apply" => Some(Self::WallpaperApply),
            "wallpaper.pause" => Some(Self::WallpaperPause),
            "wallpaper.resume" => Some(Self::WallpaperResume),
            "wallpaper.stop" => Some(Self::WallpaperStop),
            "package.import" => Some(Self::PackageImport),
            "desktop.refresh" => Some(Self::DesktopRefresh),
            "controller.quit" => Some(Self::ControllerQuit),
            "job.cancel" => Some(Self::JobCancel),
            _ => None,
        }
    }

    #[cfg(windows)]
    pub(crate) const fn is_assignment(self) -> bool {
        matches!(
            self,
            Self::WallpaperPause | Self::WallpaperResume | Self::WallpaperStop
        )
    }

    #[cfg(windows)]
    pub(crate) const fn requires_revision(self) -> bool {
        !matches!(
            self,
            Self::DisplaysList
                | Self::WallpaperStatus
                | Self::DesktopRefresh
                | Self::ControllerQuit
                | Self::JobCancel
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case", deny_unknown_fields)]
pub enum Rejection {
    Version,
    Session,
    Unauthorized,
    StaleGeneration,
    RevisionConflict { current_revision: u64 },
    IdempotencyConflict,
    Busy,
    NotCancellable,
    InvalidPayload,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Acknowledgement {
    Accepted { replayed: bool },
    Rejected { reason: Rejection },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Cancelled,
    Disconnected,
    TimedOut,
    OperationFailed,
    ResultTooLarge,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome {
    Succeeded {
        revision: Option<u64>,
        result: Value,
    },
    /// Publication succeeded, but its optional result exceeded the wire limits.
    SucceededWithoutResult {
        revision: Option<u64>,
    },
    Failed {
        reason: Failure,
    },
    /// Publication started but its effect is unknown. Read authoritative state; do not retry.
    Indeterminate,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    Ack {
        request_id: String,
        acknowledgement: Acknowledgement,
    },
    Progress {
        request_id: String,
        percent: u8,
    },
    Final {
        request_id: String,
        outcome: Outcome,
    },
}

/// Validates the transport prefix without even reading the body.
pub fn checked_body_len(prefix: [u8; 4]) -> Result<usize, Error> {
    let size = u32::from_le_bytes(prefix) as usize;
    match size {
        0 => Err(Error::InvalidFrame),
        1..=MAX_CONTROL_BYTES => Ok(size),
        _ => Err(Error::MessageTooLarge),
    }
}

/// Rejects deep nesting before JSON parsing; strings and escapes are not containers.
pub(crate) fn check_depth(bytes: &[u8]) -> Result<(), Error> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'[' | b'{' => {
                    depth += 1;
                    if depth > MAX_JSON_DEPTH {
                        return Err(Error::Nesting);
                    }
                }
                b']' | b'}' => depth = depth.checked_sub(1).ok_or(Error::InvalidFrame)?,
                _ => {}
            }
        }
    }
    Ok(())
}

/// Decodes an already bounded control body; callers must check its prefix before allocating it.
pub fn decode_body<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    if bytes.len() > MAX_CONTROL_BYTES {
        return Err(Error::MessageTooLarge);
    }
    check_depth(bytes)?;
    serde_json::from_slice(bytes).map_err(Error::Json)
}

pub(crate) struct BoundedWriter<'a> {
    pub(crate) bytes: &'a mut Vec<u8>,
    pub(crate) limit: usize,
}

impl Write for BoundedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Encodes one four-byte little-endian prefix followed by its complete bounded JSON body.
pub fn encode_frame<T: Serialize>(value: &T, buffer: &mut Vec<u8>) -> Result<(), Error> {
    encode_frame_limited(value, buffer, MAX_CONTROL_BYTES)
}

pub(crate) fn encode_frame_limited<T: Serialize>(
    value: &T,
    buffer: &mut Vec<u8>,
    limit: usize,
) -> Result<(), Error> {
    buffer.clear();
    buffer.extend_from_slice(&[0; 4]);
    serde_json::to_writer(
        BoundedWriter {
            bytes: buffer,
            limit: limit + 4,
        },
        value,
    )
    .map_err(Error::Json)?;
    check_depth(&buffer[4..])?;
    let prefix = ((buffer.len() - 4) as u32).to_le_bytes();
    buffer[..4].copy_from_slice(&prefix);
    Ok(())
}

#[cfg(windows)]
pub(crate) fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
