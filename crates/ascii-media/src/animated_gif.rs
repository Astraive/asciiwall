//! Animated GIF encoder, muxer and reopen probe.
//!
//! Each frame is coded on its own with a local color table: frames with at most 256 distinct
//! colors keep every color exactly; busier frames are reduced to 256 colors by a deterministic
//! median cut over a 15-bit histogram, without dithering. Delays follow the cumulatively rounded
//! centisecond schedule of [`ExportFrameRate::gif_start_cs`], so timing error never exceeds 5 ms
//! and never drifts.

use std::collections::VecDeque;
use std::io::{self, Read, Write};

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

/// Largest GIF canvas edge.
const MAX_GIF_EXTENT: u32 = u16::MAX as u32;
const HISTOGRAM_BINS: usize = 1 << 15;

/// Animated GIF encoder: one LZW-coded image block per frame.
#[derive(Debug)]
pub struct GifFrameEncoder {
    width: u16,
    height: u16,
    rate: ExportFrameRate,
    ready: VecDeque<EncodedPacket>,
    capacity: usize,
    finished: bool,
}

impl GifFrameEncoder {
    /// Opens an encoder for `width x height` frames at `rate`.
    pub fn new(width: u32, height: u32, rate: ExportFrameRate) -> Result<Self, EncoderFailure> {
        if width == 0 || height == 0 || width > MAX_GIF_EXTENT || height > MAX_GIF_EXTENT {
            return Err(EncoderFailure(
                "GIF dimensions must be between 1 and 65535".to_owned(),
            ));
        }
        if !rate.gif_representable() {
            return Err(EncoderFailure(format!(
                "{}/{} fps needs GIF delays outside 2..=65535 centiseconds",
                rate.numerator(),
                rate.denominator()
            )));
        }
        Ok(Self {
            width: width as u16,
            height: height as u16,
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

impl FrameEncoder for GifFrameEncoder {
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
        check_rgb_frame(&frame, u32::from(self.width), u32::from(self.height))?;
        let delay = self.rate.gif_delay_cs(frame.pts)?;
        let quantized = quantize_rgb(&frame.data);
        let mut reconstruction = Sha256::new();
        for index in &quantized.indices {
            let at = usize::from(*index) * 3;
            reconstruction.update(&quantized.palette[at..at + 3]);
        }
        let data = image_block(self.width, self.height, delay, &quantized)?;
        self.ready.push_back(EncodedPacket {
            pts: frame.pts,
            duration: frame.duration,
            data,
            reconstruction_sha256: Some(reconstruction.finalize().into()),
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

/// Builds one GIF image block: graphic control extension (delay, keep disposal), image
/// descriptor with a local color table, and the LZW-coded indices in data sub-blocks.
fn image_block(
    width: u16,
    height: u16,
    delay: u16,
    quantized: &Quantized,
) -> Result<Vec<u8>, EncoderFailure> {
    let colors = quantized.palette.len() / 3;
    if colors == 0
        || colors > 256
        || quantized.indices.len() != usize::from(width) * usize::from(height)
    {
        return Err(EncoderFailure(
            "GIF palette or index count is invalid".to_owned(),
        ));
    }
    let table_bits = colors.next_power_of_two().trailing_zeros().max(1);
    let table_entries = 1_usize << table_bits;
    let mut block = Vec::with_capacity(32 + table_entries * 3 + quantized.indices.len());
    block.extend_from_slice(&[0x21, 0xF9, 0x04, 0x04]);
    block.extend_from_slice(&delay.to_le_bytes());
    block.extend_from_slice(&[0x00, 0x00, 0x2C, 0, 0, 0, 0]);
    block.extend_from_slice(&width.to_le_bytes());
    block.extend_from_slice(&height.to_le_bytes());
    block.push(0x80 | (table_bits as u8 - 1));
    block.extend_from_slice(&quantized.palette);
    block.resize(block.len() + (table_entries - colors) * 3, 0);
    let minimum_code_size = table_bits.max(2) as u8;
    block.push(minimum_code_size);
    let coded = lzw_encode(&quantized.indices, minimum_code_size);
    for piece in coded.chunks(255) {
        block.push(piece.len() as u8);
        block.extend_from_slice(piece);
    }
    block.push(0);
    Ok(block)
}

/// Least-significant-bit-first code packer.
struct BitWriter {
    bytes: Vec<u8>,
    pending: u32,
    bits: u32,
}

impl BitWriter {
    fn push(&mut self, code: u16, width: u32) {
        self.pending |= u32::from(code) << self.bits;
        self.bits += width;
        while self.bits >= 8 {
            self.bytes.push(self.pending as u8);
            self.pending >>= 8;
            self.bits -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push(self.pending as u8);
        }
        self.bytes
    }
}

/// GIF variable-width LZW (no early change). Mirrors the decoder exactly: the decoder adds a
/// table entry one code later than the encoder, so the encoder widens codes when the entry it
/// just added equals `1 << width`, and before the end code it replays the decoder's pending add.
/// A full 4096-entry table is reset with a clear code.
fn lzw_encode(indices: &[u8], minimum_code_size: u8) -> Vec<u8> {
    const MAX_CODES: u16 = 4096;
    let clear = 1_u16 << minimum_code_size;
    let end = clear + 1;
    let initial_width = u32::from(minimum_code_size) + 1;
    let mut out = BitWriter {
        bytes: Vec::with_capacity(indices.len()),
        pending: 0,
        bits: 0,
    };
    let mut table: std::collections::HashMap<u32, u16> = std::collections::HashMap::new();
    let mut width = initial_width;
    let mut next = end + 1;
    let mut emitted_since_clear = 0_u32;
    out.push(clear, width);
    let Some((&first, rest)) = indices.split_first() else {
        out.push(end, width);
        return out.finish();
    };
    let mut prefix = u16::from(first);
    for &index in rest {
        let key = (u32::from(prefix) << 8) | u32::from(index);
        if let Some(&code) = table.get(&key) {
            prefix = code;
            continue;
        }
        out.push(prefix, width);
        emitted_since_clear += 1;
        table.insert(key, next);
        if next == 1 << width && width < 12 {
            width += 1;
        }
        next += 1;
        if next == MAX_CODES {
            out.push(clear, width);
            table.clear();
            width = initial_width;
            next = end + 1;
            emitted_since_clear = 0;
        }
        prefix = u16::from(index);
    }
    out.push(prefix, width);
    emitted_since_clear += 1;
    if emitted_since_clear >= 2 && next == 1 << width && width < 12 {
        width += 1;
    }
    out.push(end, width);
    out.finish()
}

/// A frame reduced to at most 256 colors.
struct Quantized {
    /// RGB triples.
    palette: Vec<u8>,
    /// One palette index per pixel.
    indices: Vec<u8>,
}

fn pack(rgb: &[u8]) -> u32 {
    (u32::from(rgb[0]) << 16) | (u32::from(rgb[1]) << 8) | u32::from(rgb[2])
}

/// Exact palette when the frame has at most 256 colors, otherwise a deterministic median cut.
fn quantize_rgb(rgb: &[u8]) -> Quantized {
    let mut colors: Vec<u32> = Vec::with_capacity(257);
    for pixel in rgb.as_chunks::<3>().0 {
        let key = pack(pixel);
        if let Err(at) = colors.binary_search(&key) {
            if colors.len() == 256 {
                return median_cut(rgb);
            }
            colors.insert(at, key);
        }
    }
    let palette = colors
        .iter()
        .flat_map(|key| [(key >> 16) as u8, (key >> 8) as u8, *key as u8])
        .collect();
    let indices = rgb
        .as_chunks::<3>()
        .0
        .iter()
        .map(|pixel| colors.binary_search(&pack(pixel)).unwrap_or(0) as u8)
        .collect();
    Quantized { palette, indices }
}

fn bin_of(pixel: &[u8]) -> usize {
    (usize::from(pixel[0] >> 3) << 10)
        | (usize::from(pixel[1] >> 3) << 5)
        | usize::from(pixel[2] >> 3)
}

const fn bin_coord(bin: usize, axis: usize) -> u8 {
    ((bin >> (10 - 5 * axis)) & 31) as u8
}

#[derive(Clone, Copy)]
struct ColorBox {
    low: [u8; 3],
    high: [u8; 3],
    count: u64,
}

struct Histogram {
    counts: Vec<u32>,
    sums: Vec<[u64; 3]>,
}

impl Histogram {
    fn bins(&self, cube: &ColorBox) -> impl Iterator<Item = usize> + '_ {
        let [r0, g0, b0] = cube.low;
        let [r1, g1, b1] = cube.high;
        (r0..=r1).flat_map(move |r| {
            (g0..=g1).flat_map(move |g| {
                (b0..=b1)
                    .map(move |b| (usize::from(r) << 10) | (usize::from(g) << 5) | usize::from(b))
            })
        })
    }

    /// Shrinks `cube` to the bounds of its non-empty bins and recounts it.
    fn shrink(&self, cube: ColorBox) -> ColorBox {
        let mut low = [31_u8; 3];
        let mut high = [0_u8; 3];
        let mut count = 0_u64;
        for bin in self.bins(&cube) {
            if self.counts[bin] == 0 {
                continue;
            }
            count += u64::from(self.counts[bin]);
            for axis in 0..3 {
                let value = bin_coord(bin, axis);
                low[axis] = low[axis].min(value);
                high[axis] = high[axis].max(value);
            }
        }
        ColorBox { low, high, count }
    }

    fn split(&self, cube: ColorBox) -> Option<(ColorBox, ColorBox)> {
        let spans = [0, 1, 2].map(|axis| cube.high[axis] - cube.low[axis]);
        let axis = (0..3).max_by_key(|axis| (spans[*axis], 2 - axis))?;
        if spans[axis] == 0 {
            return None;
        }
        let mut per_value = [0_u64; 32];
        for bin in self.bins(&cube) {
            per_value[usize::from(bin_coord(bin, axis))] += u64::from(self.counts[bin]);
        }
        let mut cut = cube.low[axis];
        let mut seen = 0_u64;
        for value in cube.low[axis]..cube.high[axis] {
            seen += per_value[usize::from(value)];
            cut = value;
            if seen * 2 >= cube.count {
                break;
            }
        }
        let mut left = cube;
        left.high[axis] = cut;
        let mut right = cube;
        right.low[axis] = cut + 1;
        Some((self.shrink(left), self.shrink(right)))
    }

    fn mean(&self, cube: &ColorBox) -> [u8; 3] {
        let mut sum = [0_u64; 3];
        for bin in self.bins(cube) {
            for (channel, total) in sum.iter_mut().enumerate() {
                *total += self.sums[bin][channel];
            }
        }
        sum.map(|total| ((total + cube.count / 2) / cube.count.max(1)) as u8)
    }
}

fn median_cut(rgb: &[u8]) -> Quantized {
    let mut histogram = Histogram {
        counts: vec![0; HISTOGRAM_BINS],
        sums: vec![[0; 3]; HISTOGRAM_BINS],
    };
    for pixel in rgb.as_chunks::<3>().0 {
        let bin = bin_of(pixel);
        histogram.counts[bin] += 1;
        for channel in 0..3 {
            histogram.sums[bin][channel] += u64::from(pixel[channel]);
        }
    }
    let mut boxes = vec![histogram.shrink(ColorBox {
        low: [0; 3],
        high: [31; 3],
        count: 0,
    })];
    while boxes.len() < 256 {
        let candidate = boxes
            .iter()
            .enumerate()
            .filter(|(_, cube)| (0..3).any(|axis| cube.high[axis] > cube.low[axis]))
            .max_by_key(|(index, cube)| {
                let span = (0..3)
                    .map(|axis| u64::from(cube.high[axis] - cube.low[axis]))
                    .max()
                    .unwrap_or(0);
                (cube.count * span, usize::MAX - index)
            })
            .map(|(index, _)| index);
        let Some(index) = candidate else { break };
        let Some((left, right)) = histogram.split(boxes[index]) else {
            break;
        };
        boxes[index] = left;
        boxes.push(right);
    }
    let palette: Vec<[u8; 3]> = boxes.iter().map(|cube| histogram.mean(cube)).collect();
    let mut nearest = vec![u16::MAX; HISTOGRAM_BINS];
    let mut indices = Vec::with_capacity(rgb.len() / 3);
    for pixel in rgb.as_chunks::<3>().0 {
        let bin = bin_of(pixel);
        if nearest[bin] == u16::MAX {
            let count = u64::from(histogram.counts[bin]).max(1);
            let center = histogram.sums[bin].map(|sum| ((sum + count / 2) / count) as i32);
            let best = palette
                .iter()
                .enumerate()
                .min_by_key(|(_, color)| {
                    (0..3)
                        .map(|channel| {
                            let delta = center[channel] - i32::from(color[channel]);
                            delta * delta
                        })
                        .sum::<i32>()
                })
                .map_or(0, |(index, _)| index);
            nearest[bin] = best as u16;
        }
        indices.push(nearest[bin] as u8);
    }
    Quantized {
        palette: palette.into_iter().flatten().collect(),
        indices,
    }
}

/// Writes a looping GIF89a container around packets from [`GifFrameEncoder`].
#[derive(Debug)]
pub struct GifMuxer<W: Write> {
    out: W,
    width: u16,
    height: u16,
    expected_frames: u64,
    frames_written: u64,
    header_written: bool,
    finished: bool,
}

impl<W: Write> GifMuxer<W> {
    /// Prepares a container of exactly `frame_count` frames; nothing is written until the
    /// first packet or [`Self::finish`].
    pub fn new(out: W, width: u32, height: u32, frame_count: u64) -> io::Result<Self> {
        if width == 0 || height == 0 || width > MAX_GIF_EXTENT || height > MAX_GIF_EXTENT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "GIF dimensions must be between 1 and 65535",
            ));
        }
        if frame_count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "an animation needs at least one frame",
            ));
        }
        Ok(Self {
            out,
            width: width as u16,
            height: height as u16,
            expected_frames: frame_count,
            frames_written: 0,
            header_written: false,
            finished: false,
        })
    }

    fn write_header(&mut self) -> io::Result<()> {
        if self.header_written {
            return Ok(());
        }
        let mut header = Vec::with_capacity(32);
        header.extend_from_slice(b"GIF89a");
        header.extend_from_slice(&self.width.to_le_bytes());
        header.extend_from_slice(&self.height.to_le_bytes());
        // No global color table; every frame carries a local table.
        header.extend_from_slice(&[0, 0, 0]);
        // NETSCAPE2.0 application extension: loop forever.
        header.extend_from_slice(&[0x21, 0xFF, 0x0B]);
        header.extend_from_slice(b"NETSCAPE2.0");
        header.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
        self.out.write_all(&header)?;
        self.header_written = true;
        Ok(())
    }

    /// Appends one image block in presentation order.
    pub fn write_packet(&mut self, packet: &EncodedPacket) -> io::Result<()> {
        if self.finished || self.frames_written >= self.expected_frames {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "more GIF frames than declared",
            ));
        }
        if packet.pts != self.frames_written || !packet.data.starts_with(&[0x21, 0xF9]) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "GIF packets must be image blocks in presentation order",
            ));
        }
        self.write_header()?;
        self.out.write_all(&packet.data)?;
        self.frames_written += 1;
        Ok(())
    }

    /// Writes the trailer after checking that every declared frame arrived.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.frames_written != self.expected_frames {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "GIF finished before every declared frame was written",
            ));
        }
        self.write_header()?;
        if !self.finished {
            self.out.write_all(&[0x3B])?;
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

/// Reopens a GIF with the `gif` crate decoder and checks it against `rate`.
pub fn probe_gif(
    input: impl Read,
    rate: ExportFrameRate,
    limits: &ProbeLimits,
    cancel: &CancellationToken,
) -> Result<AnimatedExportProbe, AnimatedProbeError> {
    check_cancelled(cancel)?;
    let decode = |error: gif::DecodingError| AnimatedProbeError::Decode(error.to_string());
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::Indexed);
    options.set_memory_limit(gif::MemoryLimit::Bytes(
        std::num::NonZeroU64::new(limits.max_canvas_bytes.max(1)).expect("non-zero"),
    ));
    options.check_frame_consistency(true);
    // `check_lzw_end_code` stays off: gif 0.14 reports "End-Code Not Found" for valid streams
    // whenever the end code was not yet buffered when a frame's pixels filled up, so the result
    // depends on read chunking. Every frame is instead verified against the encoder's
    // reconstruction digests, and the encoder's LZW stream is checked by a strict reference
    // decoder in the unit tests.
    let mut decoder = options.read_info(input).map_err(decode)?;
    let (width, height) = (u32::from(decoder.width()), u32::from(decoder.height()));
    canvas_bytes(width, height, limits)?;
    let loops_forever = decoder.repeat() == gif::Repeat::Infinite;
    let global = decoder.global_palette().map(<[u8]>::to_vec);
    let mut probe = AnimatedExportProbe {
        width,
        height,
        frame_count: 0,
        loops_forever,
        timeline_exact: true,
        frame_rgb_sha256: Vec::new(),
    };
    while let Some(frame) = decoder.read_next_frame().map_err(decode)? {
        check_cancelled(cancel)?;
        if probe.frame_count >= limits.max_frames {
            return Err(AnimatedProbeError::Limit("frame count"));
        }
        if (frame.left, frame.top) != (0, 0)
            || (u32::from(frame.width), u32::from(frame.height)) != (width, height)
        {
            return Err(AnimatedProbeError::Structure(
                "a frame does not cover the whole canvas".to_owned(),
            ));
        }
        if frame.transparent.is_some() || frame.interlaced {
            return Err(AnimatedProbeError::Structure(
                "a frame uses transparency or interlacing".to_owned(),
            ));
        }
        let palette = frame
            .palette
            .as_deref()
            .or(global.as_deref())
            .ok_or_else(|| AnimatedProbeError::Structure("a frame has no palette".to_owned()))?;
        let mut digest = Sha256::new();
        for index in frame.buffer.iter() {
            let at = usize::from(*index) * 3;
            let color = palette.get(at..at + 3).ok_or_else(|| {
                AnimatedProbeError::Structure("a pixel indexes past its palette".to_owned())
            })?;
            digest.update(color);
        }
        let expected = rate.gif_delay_cs(probe.frame_count).ok();
        probe.timeline_exact &= expected == Some(frame.delay);
        probe.frame_rgb_sha256.push(digest.finalize().into());
        probe.frame_count += 1;
    }
    if probe.frame_count == 0 {
        return Err(AnimatedProbeError::Structure("no frames".to_owned()));
    }
    Ok(probe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_palette_is_sorted_and_lossless() {
        let rgb = [9, 9, 9, 1, 2, 3, 9, 9, 9, 255, 0, 0];
        let quantized = quantize_rgb(&rgb);
        assert_eq!(quantized.palette, vec![1, 2, 3, 9, 9, 9, 255, 0, 0]);
        assert_eq!(quantized.indices, vec![1, 0, 1, 2]);
    }

    /// Strict reference GIF LZW decoder: the stream must start with a clear code, end with the
    /// end code right after the last pixel, and carry only zero padding bits afterwards.
    fn reference_decode(data: &[u8], minimum_code_size: u8, pixels: usize) -> Vec<u8> {
        let clear = 1_usize << minimum_code_size;
        let end = clear + 1;
        let mut bit = 0_usize;
        let mut read = |width: usize| {
            let mut code = 0_usize;
            for offset in 0..width {
                let position = bit + offset;
                let byte = *data
                    .get(position / 8)
                    .expect("stream ended before end code");
                code |= usize::from((byte >> (position % 8)) & 1) << offset;
            }
            bit += width;
            code
        };
        let mut width = usize::from(minimum_code_size) + 1;
        let mut table: Vec<Vec<u8>> = Vec::new();
        let mut previous: Option<usize> = None;
        let mut out = Vec::new();
        let mut first = true;
        loop {
            let code = read(width);
            if first {
                assert_eq!(code, clear, "stream must start with a clear code");
                first = false;
            }
            if code == clear {
                table = (0..clear).map(|value| vec![value as u8]).collect();
                table.push(Vec::new());
                table.push(Vec::new());
                width = usize::from(minimum_code_size) + 1;
                previous = None;
                continue;
            }
            if code == end {
                break;
            }
            let entry = match previous {
                None => table[code].clone(),
                Some(prior) => {
                    let mut entry = if code < table.len() {
                        table[code].clone()
                    } else {
                        assert_eq!(code, table.len(), "code beyond the table");
                        let mut entry = table[prior].clone();
                        entry.push(table[prior][0]);
                        entry
                    };
                    if code < table.len() {
                        let mut added = table[prior].clone();
                        added.push(entry[0]);
                        if table.len() < 4096 {
                            table.push(added);
                        }
                    } else {
                        table.push(entry.clone());
                        entry = table[code].clone();
                    }
                    entry
                }
            };
            out.extend_from_slice(&entry);
            previous = Some(code);
            if table.len() == 1 << width && width < 12 {
                width += 1;
            }
            assert!(out.len() <= pixels, "stream decodes past the frame");
        }
        assert_eq!(out.len(), pixels, "end code before the last pixel");
        let total_bits = data.len() * 8;
        assert!(total_bits - bit < 8, "whole bytes follow the end code");
        for position in bit..total_bits {
            assert_eq!(
                (data[position / 8] >> (position % 8)) & 1,
                0,
                "non-zero padding"
            );
        }
        out
    }

    /// Splits an image block into its minimum code size and joined LZW sub-block data.
    fn lzw_payload(block: &[u8]) -> (u8, Vec<u8>) {
        let table_bits = (block[17] & 0x07) + 1;
        let mut position = 18 + 3 * (1_usize << table_bits);
        let minimum_code_size = block[position];
        position += 1;
        let mut data = Vec::new();
        loop {
            let length = usize::from(block[position]);
            position += 1;
            if length == 0 {
                break;
            }
            data.extend_from_slice(&block[position..position + length]);
            position += length;
        }
        assert_eq!(position, block.len(), "bytes after the block terminator");
        (minimum_code_size, data)
    }

    fn lax_decode(block_width: u16, block_height: u16, block: &[u8]) -> Vec<u8> {
        let mut file = Vec::new();
        file.extend_from_slice(b"GIF89a");
        file.extend_from_slice(&block_width.to_le_bytes());
        file.extend_from_slice(&block_height.to_le_bytes());
        file.extend_from_slice(&[0, 0, 0]);
        file.extend_from_slice(block);
        file.push(0x3B);
        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::Indexed);
        options.check_frame_consistency(true);
        let mut decoder = options.read_info(file.as_slice()).unwrap();
        let frame = decoder.read_next_frame().unwrap().unwrap().buffer.to_vec();
        assert!(decoder.read_next_frame().unwrap().is_none());
        frame
    }

    #[test]
    fn lzw_round_trips_through_strict_reference_and_gif_decoders() {
        // Deterministic xorshift data across code-width boundaries and table resets.
        let mut state = 0x2545_F491_u32;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        for (width, height) in [
            (1_u16, 1_u16),
            (2, 1),
            (32, 36),
            (64, 64),
            (200, 150),
            (7, 3),
        ] {
            for colors in [1_usize, 2, 3, 4, 5, 16, 17, 100, 128, 129, 256] {
                let pixels = usize::from(width) * usize::from(height);
                let runs = random() % 3;
                let indices: Vec<u8> = (0..pixels)
                    .map(|position| match runs {
                        0 => (random() as usize % colors) as u8,
                        1 => ((position / 7) % colors) as u8,
                        _ => ((position * 7) % colors) as u8,
                    })
                    .collect();
                let palette: Vec<u8> = (0..colors * 3).map(|byte| byte as u8).collect();
                let quantized = Quantized { palette, indices };
                let block = image_block(width, height, 5, &quantized).unwrap();
                let (minimum_code_size, data) = lzw_payload(&block);
                assert_eq!(
                    reference_decode(&data, minimum_code_size, pixels),
                    quantized.indices,
                    "{width}x{height} with {colors} colors"
                );
                assert_eq!(lax_decode(width, height, &block), quantized.indices);
            }
        }
    }

    #[test]
    fn median_cut_is_deterministic_and_bounded() {
        let rgb: Vec<u8> = (0..64 * 64)
            .flat_map(|i: u32| [(i % 256) as u8, (i / 16 % 256) as u8, (i * 7 % 256) as u8])
            .collect();
        let first = quantize_rgb(&rgb);
        let second = quantize_rgb(&rgb);
        assert!(first.palette.len() <= 256 * 3);
        assert_eq!(first.palette, second.palette);
        assert_eq!(first.indices, second.indices);
        assert!(
            first
                .indices
                .iter()
                .all(|index| usize::from(*index) * 3 < first.palette.len())
        );
    }
}
