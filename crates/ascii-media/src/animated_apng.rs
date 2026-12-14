//! Lossless APNG encoder, muxer and reopen probe.
//!
//! Each frame is filtered and deflated by the `png` crate into one zlib stream (the packet). The
//! muxer writes the PNG signature, `IHDR` (8-bit truecolor), `sRGB`, `acTL` (looping forever),
//! then for every frame an `fcTL` with the exact `denominator/numerator` second delay followed by
//! `IDAT` (first frame, which is also the default image) or `fdAT` chunks, and `IEND`.

use std::collections::VecDeque;
use std::io::{self, BufReader, Read, Seek, Write};

use ascii_core::CancellationToken;
use sha2::{Digest, Sha256};

use crate::animated_export::{
    AnimatedExportProbe, AnimatedProbeError, DEFAULT_ENCODER_QUEUE, ExportFrameRate, ProbeLimits,
    canvas_bytes, check_cancelled, check_rgb_frame,
};
use crate::{
    EncodeFrame, EncodeTimeBase, EncodedPacket, EncoderFailure, FrameEncoder, ReceiveOutcome,
    SendOutcome,
};

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
/// Largest data length of one written `IDAT`/`fdAT` chunk.
const MAX_CHUNK_DATA: usize = 1 << 20;
/// Largest accepted PNG edge (the format allows 2^31 - 1; exports are far smaller).
const MAX_APNG_EXTENT: u32 = 1 << 16;

/// Lossless APNG encoder: one zlib stream of filtered scanlines per frame.
#[derive(Debug)]
pub struct ApngFrameEncoder {
    width: u32,
    height: u32,
    rate: ExportFrameRate,
    ready: VecDeque<EncodedPacket>,
    capacity: usize,
    finished: bool,
}

impl ApngFrameEncoder {
    /// Opens an encoder for `width x height` frames at `rate`.
    pub fn new(width: u32, height: u32, rate: ExportFrameRate) -> Result<Self, EncoderFailure> {
        if width == 0 || height == 0 || width > MAX_APNG_EXTENT || height > MAX_APNG_EXTENT {
            return Err(EncoderFailure(
                "APNG dimensions must be between 1 and 65536".to_owned(),
            ));
        }
        rate.apng_delay()?;
        Ok(Self {
            width,
            height,
            rate,
            ready: VecDeque::new(),
            capacity: DEFAULT_ENCODER_QUEUE,
            finished: false,
        })
    }

    /// Sets how many coded packets may wait before input is refused (minimum one).
    #[must_use]
    pub fn with_queue_capacity(mut self, capacity: usize) -> Self {
        self.capacity = capacity.max(1);
        self
    }
}

impl FrameEncoder for ApngFrameEncoder {
    fn time_base(&self) -> EncodeTimeBase {
        self.rate.time_base()
    }

    fn send_frame(&mut self, frame: EncodeFrame) -> Result<SendOutcome, EncoderFailure> {
        if self.finished {
            return Err(EncoderFailure("frame sent after end of input".to_owned()));
        }
        if self.ready.len() >= self.capacity {
            return Ok(SendOutcome::Full(frame));
        }
        check_rgb_frame(&frame, self.width, self.height)?;
        let data = deflate_frame(self.width, self.height, &frame.data)?;
        self.ready.push_back(EncodedPacket {
            pts: frame.pts,
            duration: frame.duration,
            data,
            reconstruction_sha256: Some(Sha256::digest(&frame.data).into()),
        });
        Ok(SendOutcome::Accepted)
    }

    fn finish_input(&mut self) -> Result<(), EncoderFailure> {
        self.finished = true;
        Ok(())
    }

    fn receive_packet(&mut self) -> Result<ReceiveOutcome, EncoderFailure> {
        Ok(match self.ready.pop_front() {
            Some(packet) => ReceiveOutcome::Packet(packet),
            None if self.finished => ReceiveOutcome::Finished,
            None => ReceiveOutcome::NeedInput,
        })
    }
}

/// Filters and deflates one RGB8 frame, returning the concatenated `IDAT` payload.
fn deflate_frame(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, EncoderFailure> {
    let failure = |error: png::EncodingError| EncoderFailure(format!("PNG coding failed: {error}"));
    let mut still = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut still, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Balanced);
        encoder.set_filter(png::Filter::Adaptive);
        let mut writer = encoder.write_header().map_err(failure)?;
        writer.write_image_data(rgb).map_err(failure)?;
        writer.finish().map_err(failure)?;
    }
    let mut payload = Vec::new();
    for chunk in chunks(&still)? {
        if chunk.kind == *b"IDAT" {
            payload.extend_from_slice(chunk.data);
        }
    }
    Ok(payload)
}

struct Chunk<'a> {
    kind: [u8; 4],
    data: &'a [u8],
}

fn chunks(png: &[u8]) -> Result<Vec<Chunk<'_>>, EncoderFailure> {
    let broken = || EncoderFailure("PNG coder produced a malformed stream".to_owned());
    let mut rest = png.strip_prefix(&PNG_SIGNATURE).ok_or_else(broken)?;
    let mut found = Vec::new();
    while !rest.is_empty() {
        let length = rest
            .get(..4)
            .map(|bytes| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
            .ok_or_else(broken)?;
        let kind: [u8; 4] = rest
            .get(4..8)
            .ok_or_else(broken)?
            .try_into()
            .map_err(|_| broken())?;
        let data = rest.get(8..8 + length).ok_or_else(broken)?;
        rest = rest.get(12 + length..).ok_or_else(broken)?;
        found.push(Chunk { kind, data });
    }
    Ok(found)
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0_u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
};

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0_u32;
    for part in parts {
        for byte in *part {
            crc = CRC_TABLE[((crc ^ u32::from(*byte)) & 0xFF) as usize] ^ (crc >> 8);
        }
    }
    !crc
}

/// Writes an APNG container around packets from [`ApngFrameEncoder`].
#[derive(Debug)]
pub struct ApngMuxer<W: Write> {
    out: W,
    width: u32,
    height: u32,
    delay: (u16, u16),
    expected_frames: u32,
    frames_written: u32,
    sequence: u32,
    header_written: bool,
    finished: bool,
}

impl<W: Write> ApngMuxer<W> {
    /// Prepares a looping animation of exactly `frame_count` frames at `rate`; nothing is
    /// written until the first packet or [`Self::finish`].
    pub fn new(
        out: W,
        width: u32,
        height: u32,
        frame_count: u64,
        rate: ExportFrameRate,
    ) -> io::Result<Self> {
        let invalid = |why: &str| io::Error::new(io::ErrorKind::InvalidInput, why.to_owned());
        if width == 0 || height == 0 || width > MAX_APNG_EXTENT || height > MAX_APNG_EXTENT {
            return Err(invalid("APNG dimensions must be between 1 and 65536"));
        }
        let expected_frames = u32::try_from(frame_count)
            .ok()
            .filter(|count| *count > 0 && *count < u32::MAX / 4)
            .ok_or_else(|| invalid("APNG frame count is out of range"))?;
        let delay = rate
            .apng_delay()
            .map_err(|error| invalid(&error.to_string()))?;
        Ok(Self {
            out,
            width,
            height,
            delay,
            expected_frames,
            frames_written: 0,
            sequence: 0,
            header_written: false,
            finished: false,
        })
    }

    fn chunk(&mut self, kind: &[u8; 4], data: &[u8]) -> io::Result<()> {
        let length = u32::try_from(data.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "chunk too large"))?;
        self.out.write_all(&length.to_be_bytes())?;
        self.out.write_all(kind)?;
        self.out.write_all(data)?;
        self.out.write_all(&crc32(&[kind, data]).to_be_bytes())
    }

    fn write_header(&mut self) -> io::Result<()> {
        if self.header_written {
            return Ok(());
        }
        self.out.write_all(&PNG_SIGNATURE)?;
        let mut header = Vec::with_capacity(13);
        header.extend_from_slice(&self.width.to_be_bytes());
        header.extend_from_slice(&self.height.to_be_bytes());
        // 8-bit truecolor, deflate, adaptive filtering, no interlace.
        header.extend_from_slice(&[8, 2, 0, 0, 0]);
        self.chunk(b"IHDR", &header)?;
        self.chunk(b"sRGB", &[0])?;
        let mut control = Vec::with_capacity(8);
        control.extend_from_slice(&self.expected_frames.to_be_bytes());
        control.extend_from_slice(&0_u32.to_be_bytes());
        self.chunk(b"acTL", &control)?;
        self.header_written = true;
        Ok(())
    }

    fn next_sequence(&mut self) -> u32 {
        let sequence = self.sequence;
        self.sequence += 1;
        sequence
    }

    /// Appends one frame in presentation order.
    pub fn write_packet(&mut self, packet: &EncodedPacket) -> io::Result<()> {
        if self.finished || self.frames_written >= self.expected_frames {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "more APNG frames than declared",
            ));
        }
        if packet.pts != u64::from(self.frames_written) || packet.data.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "APNG packets must be non-empty and in presentation order",
            ));
        }
        self.write_header()?;
        let mut control = Vec::with_capacity(26);
        control.extend_from_slice(&self.next_sequence().to_be_bytes());
        control.extend_from_slice(&self.width.to_be_bytes());
        control.extend_from_slice(&self.height.to_be_bytes());
        control.extend_from_slice(&0_u32.to_be_bytes());
        control.extend_from_slice(&0_u32.to_be_bytes());
        control.extend_from_slice(&self.delay.0.to_be_bytes());
        control.extend_from_slice(&self.delay.1.to_be_bytes());
        // dispose_op NONE, blend_op SOURCE: every frame replaces the whole canvas.
        control.extend_from_slice(&[0, 0]);
        self.chunk(b"fcTL", &control)?;
        for piece in packet.data.chunks(MAX_CHUNK_DATA) {
            if self.frames_written == 0 {
                self.chunk(b"IDAT", piece)?;
            } else {
                let mut frame_data = Vec::with_capacity(piece.len() + 4);
                frame_data.extend_from_slice(&self.next_sequence().to_be_bytes());
                frame_data.extend_from_slice(piece);
                self.chunk(b"fdAT", &frame_data)?;
            }
        }
        self.frames_written += 1;
        Ok(())
    }

    /// Writes `IEND` after checking that every declared frame arrived.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.frames_written != self.expected_frames {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "APNG finished before every declared frame was written",
            ));
        }
        if !self.finished {
            self.chunk(b"IEND", &[])?;
            self.out.flush()?;
            self.finished = true;
        }
        Ok(())
    }

    /// Mutable access to the sink.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.out
    }
}

/// Reopens an APNG with the `png` crate decoder and checks it against `rate`.
pub fn probe_apng<R: Read + Seek>(
    input: R,
    rate: ExportFrameRate,
    limits: &ProbeLimits,
    cancel: &CancellationToken,
) -> Result<AnimatedExportProbe, AnimatedProbeError> {
    check_cancelled(cancel)?;
    let decode = |error: png::DecodingError| AnimatedProbeError::Decode(error.to_string());
    let structure = |why: &str| AnimatedProbeError::Structure(why.to_owned());
    let max_bytes = usize::try_from(limits.max_canvas_bytes).unwrap_or(usize::MAX);
    let decoder =
        png::Decoder::new_with_limits(BufReader::new(input), png::Limits { bytes: max_bytes });
    let mut reader = decoder.read_info().map_err(decode)?;
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    canvas_bytes(width, height, limits)?;
    if info.color_type != png::ColorType::Rgb || info.bit_depth != png::BitDepth::Eight {
        return Err(structure("not an 8-bit truecolor APNG"));
    }
    let control = info
        .animation_control
        .ok_or_else(|| structure("missing acTL: not an animated PNG"))?;
    if u64::from(control.num_frames) > limits.max_frames {
        return Err(AnimatedProbeError::Limit("frame count"));
    }
    if info.frame_control.is_none() {
        return Err(structure("the default image is not part of the animation"));
    }
    let (delay_num, delay_den) = rate
        .apng_delay()
        .map_err(|error| AnimatedProbeError::Structure(error.0))?;
    let mut buffer = vec![
        0_u8;
        reader
            .output_buffer_size()
            .ok_or_else(|| structure("size"))?
    ];
    let mut probe = AnimatedExportProbe {
        width,
        height,
        frame_count: 0,
        loops_forever: control.num_plays == 0,
        timeline_exact: true,
        frame_rgb_sha256: Vec::new(),
    };
    for _ in 0..control.num_frames {
        check_cancelled(cancel)?;
        let output = reader.next_frame(&mut buffer).map_err(decode)?;
        let frame = reader
            .info()
            .frame_control
            .ok_or_else(|| structure("frame without fcTL"))?;
        if (frame.x_offset, frame.y_offset, frame.width, frame.height) != (0, 0, width, height)
            || (output.width, output.height) != (width, height)
        {
            return Err(structure("a frame does not cover the whole canvas"));
        }
        if frame.dispose_op != png::DisposeOp::None || frame.blend_op != png::BlendOp::Source {
            return Err(structure("a frame composes over earlier frames"));
        }
        let stored_den = if frame.delay_den == 0 {
            100
        } else {
            u32::from(frame.delay_den)
        };
        probe.timeline_exact &= u64::from(frame.delay_num) * u64::from(delay_den)
            == u64::from(delay_num) * u64::from(stored_den);
        let row = width as usize * 3;
        let mut digest = Sha256::new();
        for line in buffer.chunks(output.line_size).take(height as usize) {
            digest.update(&line[..row]);
        }
        probe.frame_rgb_sha256.push(digest.finalize().into());
        probe.frame_count += 1;
    }
    reader.finish().map_err(decode)?;
    if probe.frame_count == 0 {
        return Err(structure("no frames"));
    }
    Ok(probe)
}
