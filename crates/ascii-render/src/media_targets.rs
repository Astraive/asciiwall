//! ASCII clip and animated video [`ExportProducer`]s (VID-014 with VID-012 and VID-013).
//!
//! Both producers pull deterministic frames from an [`AsciiFrameSequence`] in strict index order
//! and write into the transaction's staging sink, so they inherit its destination-filesystem
//! staging, size limit, cancellation, validation-before-publish and no-clobber rules.
//!
//! - [`ClipExportProducer`] streams frames through [`ascii_media::ClipWriter`] (uncompressed v1)
//!   and validates by reopening the staged bytes with [`ascii_media::ClipReader`], comparing the
//!   frame count, grid, glyph table, every rational timestamp and every frame's cell digest.
//! - [`VideoExportProducer`] rasterizes each frame on the CPU ([`crate::rasterize_static`]),
//!   encodes it through [`crate::export_video`] with the shipped pure-Rust GIF or APNG encoder,
//!   reopens the staged file with the independent `gif`/`png` decoder (every decoded picture must
//!   equal the encoder's reconstruction) and revalidates the staged file the same way before
//!   publication.

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, SeekFrom};
use std::sync::Arc;

use ascii_convert::GlyphTable;
use ascii_core::{AsciiFrame, Budget, CancellationToken, Error as CoreError};
use ascii_media::{
    AnimatedExportProbe, ApngFrameEncoder, ApngMuxer, ClipFrameRate, ClipReadLimits, ClipReader,
    ClipWriteCodec, ClipWriteError, ClipWriteLimits, ClipWriter, ClipWriterConfig, DecodeResources,
    EncodeFrame, EncodeTimeBase, EncodedPacket, EncoderFailure, ExportFrameRate, FrameEncoder,
    GifFrameEncoder, GifMuxer, ProbeLimits, ReceiveOutcome, SendOutcome, VideoContainer,
    VideoEncodeMode, VideoExportAudio, VideoPixelFormat, VideoStreamCodec, probe_apng, probe_gif,
    video_encoder_capabilities,
};
use sha2::{Digest, Sha256};

use crate::commit::{
    ExportProducer, ExportSink, ProduceError, ProducedMetadata, TargetKind, ValidationReport,
    read_bounded,
};
use crate::cpu_raster::rasterize_static;
use crate::video_export::{
    ByteLedger, VideoExportBudget, VideoExportError, VideoExportRequest, VideoFrameSource,
    VideoProbe, VideoTarget, export_video,
};

/// Deterministic frames to export, pulled in index order `0, 1, 2, ...` exactly once each.
pub trait AsciiFrameSequence {
    /// Number of frames (positive).
    fn frame_count(&self) -> u64;
    /// Grid every frame has, as `(columns, rows)`.
    fn grid(&self) -> (u32, u32);
    /// Produces frame `index`, bound to the export's glyph table.
    ///
    /// # Errors
    /// Returns the core error that stopped conversion (including [`CoreError::Cancelled`]).
    fn frame(&mut self, index: u64, cancel: &CancellationToken) -> Result<AsciiFrame, CoreError>;
}

/// What a sequence export records in its receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SequenceExportSpec {
    /// Reduced frame rate `(numerator, denominator)` in frames per second.
    pub frame_rate: (u32, u32),
    /// Digest of the recipe/spec that determines every frame.
    pub source_digest: [u8; 32],
    /// Conversion identity (matcher, colors, repertoire, timeline).
    pub algorithm: String,
    /// Limitations the caller discloses (for example lost interaction).
    pub limitations: Vec<String>,
}

/// Why a sequence frame was refused before it reached a writer.
#[derive(Debug)]
pub enum SequenceExportError {
    /// The sequence returned a frame whose grid differs from [`AsciiFrameSequence::grid`].
    GridChanged {
        /// Frame index.
        frame: u64,
    },
    /// Conversion failed.
    Frame(CoreError),
    /// The clip writer refused the stream.
    Clip(ClipWriteError),
}

impl std::fmt::Display for SequenceExportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GridChanged { frame } => {
                write!(formatter, "frame {frame} changed the exported grid")
            }
            Self::Frame(error) => write!(formatter, "frame conversion failed: {error}"),
            Self::Clip(error) => write!(formatter, "clip writing failed: {error}"),
        }
    }
}

impl std::error::Error for SequenceExportError {}

fn frame_error(error: CoreError) -> ProduceError {
    match error {
        CoreError::Cancelled => ProduceError::Cancelled,
        other => ProduceError::Failed(Box::new(SequenceExportError::Frame(other))),
    }
}

fn cells_digest(frame: &AsciiFrame) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for cell in frame.cells() {
        hasher.update(cell.glyph().to_le_bytes());
        hasher.update(cell.fg_srgba8());
        hasher.update(cell.bg_srgba8());
    }
    hasher.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// ASCII clip v1 output of a frame sequence.
pub struct ClipExportProducer<'a, S> {
    sequence: RefCell<S>,
    glyphs: &'a GlyphTable,
    spec: SequenceExportSpec,
    cancellation: Arc<CancellationToken>,
    max_working_bytes: u64,
    frame_digests: RefCell<Vec<[u8; 32]>>,
}

impl<'a, S: AsciiFrameSequence> ClipExportProducer<'a, S> {
    /// Creates a producer. `cancellation` is the job's shared token (the clip writer polls it
    /// inside long frames); `max_working_bytes` bounds writer scratch and reader validation.
    #[must_use]
    pub fn new(
        sequence: S,
        glyphs: &'a GlyphTable,
        spec: SequenceExportSpec,
        cancellation: Arc<CancellationToken>,
        max_working_bytes: u64,
    ) -> Self {
        Self {
            sequence: RefCell::new(sequence),
            glyphs,
            spec,
            cancellation,
            max_working_bytes,
            frame_digests: RefCell::new(Vec::new()),
        }
    }

    fn frame_rate(&self) -> ClipFrameRate {
        ClipFrameRate {
            numerator: self.spec.frame_rate.0,
            denominator: self.spec.frame_rate.1,
        }
    }
}

fn clip_error(error: ClipWriteError) -> ProduceError {
    match error {
        ClipWriteError::Cancelled => ProduceError::Cancelled,
        ClipWriteError::Io { kind, operation } => {
            ProduceError::Io(io::Error::new(kind, format!("clip {operation} failed")))
        }
        other => ProduceError::Failed(Box::new(SequenceExportError::Clip(other))),
    }
}

impl<S: AsciiFrameSequence> ExportProducer for ClipExportProducer<'_, S> {
    fn target(&self) -> TargetKind {
        TargetKind::Clip
    }

    fn produce(
        &self,
        out: &mut dyn ExportSink,
        cancel: &CancellationToken,
    ) -> Result<ProducedMetadata, ProduceError> {
        let mut sequence = self.sequence.borrow_mut();
        let (columns, rows) = sequence.grid();
        let frame_count = sequence.frame_count();
        let config = ClipWriterConfig {
            columns,
            rows,
            glyphs: self
                .glyphs
                .glyphs()
                .iter()
                .map(|glyph| glyph.character())
                .collect(),
            frame_rate: self.frame_rate(),
            frame_count,
            codec: ClipWriteCodec::Raw,
            font_identity: Some(hex(self.glyphs.fingerprint())),
            limits: ClipWriteLimits {
                max_working_bytes: self.max_working_bytes,
                resources: DecodeResources::new(1, self.max_working_bytes),
                cancellation: Arc::clone(&self.cancellation),
            },
        };
        let mut writer = ClipWriter::new(out, config).map_err(clip_error)?;
        let mut digests = Vec::with_capacity(usize::try_from(frame_count).unwrap_or(0));
        for index in 0..frame_count {
            if cancel.is_cancelled() {
                return Err(ProduceError::Cancelled);
            }
            let frame = sequence.frame(index, cancel).map_err(frame_error)?;
            if (frame.size().columns(), frame.size().rows()) != (columns, rows) {
                return Err(ProduceError::Failed(Box::new(
                    SequenceExportError::GridChanged { frame: index },
                )));
            }
            writer.push_cells(frame.cells()).map_err(clip_error)?;
            digests.push(cells_digest(&frame));
        }
        let receipt = writer.finish().map_err(clip_error)?;
        *self.frame_digests.borrow_mut() = digests;
        let mut limitations = self.spec.limitations.clone();
        limitations.push(
            "ASCII clips keep glyph ids, cell colors and timestamps; source detail beyond the grid \
             and the font's appearance are not stored (the font is identified, not embedded)."
                .to_owned(),
        );
        Ok(ProducedMetadata {
            source_digest: self.spec.source_digest,
            font_fingerprint: Some(*self.glyphs.fingerprint()),
            grid: Some((columns, rows)),
            algorithm: format!(
                "{}; ascii-clip v1 raw, {} frames at {}/{} fps",
                self.spec.algorithm,
                receipt.frame_count,
                self.spec.frame_rate.0,
                self.spec.frame_rate.1
            ),
            backend: "ascii-media ClipWriter (uncompressed v1)".to_owned(),
            limitations,
        })
    }

    fn validate(
        &self,
        file: &mut File,
        metadata: &ProducedMetadata,
        cancel: &CancellationToken,
    ) -> Result<ValidationReport, String> {
        let limits = ClipReadLimits {
            cancellation: Arc::clone(&self.cancellation),
            ..ClipReadLimits::default()
        };
        let bytes = read_bounded(file, limits.max_input_bytes, cancel)?;
        let mut reader = ClipReader::open(&bytes, &limits, 0)
            .map_err(|error| format!("clip reader refused the output: {error}"))?;
        let expected = self.frame_digests.borrow();
        let (columns, rows) = metadata.grid.ok_or("missing grid")?;
        let glyphs: Vec<char> = self
            .glyphs
            .glyphs()
            .iter()
            .map(|glyph| glyph.character())
            .collect();
        if reader.frame_count() != expected.len() as u64
            || reader.grid_size().columns() != columns
            || reader.grid_size().rows() != rows
            || reader.glyphs() != glyphs.as_slice()
        {
            return Err("clip header differs from the produced frames".to_owned());
        }
        let cells = u64::from(columns) * u64::from(rows);
        let budget = Budget::new(cells * 16, cells * 16, cells.max(1));
        let rate = self.frame_rate();
        for (index, digest) in expected.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err("validation cancelled".to_owned());
            }
            let index = index as u64;
            let frame = reader
                .read_frame_detailed(index, &budget)
                .map_err(|error| format!("clip frame {index} does not decode: {error}"))?;
            let timing_ok = rate.pts_us(index).ok() == Some(frame.pts_us())
                && rate.duration_us(index).ok() == Some(frame.duration_us());
            if !timing_ok {
                return Err(format!("clip frame {index} has the wrong timestamp"));
            }
            if cells_digest(&frame) != *digest {
                return Err(format!(
                    "clip frame {index} cells differ from the produced frame"
                ));
            }
        }
        Ok(ValidationReport {
            reader: "ascii-clip reader",
            detail: format!(
                "{} frames of {columns}x{rows} cells reopened; every timestamp and cell digest \
                 matches",
                expected.len()
            ),
        })
    }
}

/// Animated video container written by [`VideoExportProducer`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnimatedContainer {
    /// Animated GIF (LZW, at most 256 colors per frame).
    Gif,
    /// Lossless APNG.
    Apng,
}

impl AnimatedContainer {
    /// The capability-model mode this container is exported with.
    #[must_use]
    pub const fn mode(self) -> VideoEncodeMode {
        let (container, codec) = match self {
            Self::Gif => (VideoContainer::Gif, VideoStreamCodec::GifLzw),
            Self::Apng => (VideoContainer::Apng, VideoStreamCodec::PngDeflate),
        };
        VideoEncodeMode {
            container,
            codec,
            pixel_format: VideoPixelFormat::Rgb8,
            profile: 0,
            alpha: false,
            lossless: matches!(self, Self::Apng),
            audio: VideoExportAudio::Off,
        }
    }

    fn backend(self) -> &'static str {
        match self {
            Self::Gif => "ascii-media GifFrameEncoder (in-crate pure Rust LZW, no FFmpeg)",
            Self::Apng => {
                "ascii-media ApngFrameEncoder (pure Rust deflate via png 0.18.0, no FFmpeg)"
            }
        }
    }

    fn note(self) -> &'static str {
        match self {
            Self::Gif => {
                "GIF keeps every color of frames with at most 256 colors and reduces busier \
                 frames by a deterministic median cut; delays are stored in 10 ms steps, rounded \
                 cumulatively (at most 5 ms early or late, no drift)."
            }
            Self::Apng => {
                "APNG stores every rendered pixel losslessly with exact rational frame delays; \
                 alpha is not exported (frames are opaque)."
            }
        }
    }
}

/// Canvas placement of the rendered grid inside the exported frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Placement {
    width: u32,
    height: u32,
    raster: (u32, u32),
}

impl Placement {
    fn note(self) -> Option<String> {
        (self.raster != (self.width, self.height)).then(|| {
            format!(
                "The {}x{} px glyph grid is centered on a {}x{} px canvas; uncovered pixels are \
                 opaque black and pixels outside the canvas are cropped.",
                self.raster.0, self.raster.1, self.width, self.height
            )
        })
    }
}

/// Animated GIF or APNG output of a frame sequence, rendered on the CPU.
pub struct VideoExportProducer<'a, S> {
    sequence: RefCell<S>,
    glyphs: &'a GlyphTable,
    container: AnimatedContainer,
    spec: SequenceExportSpec,
    canvas: Option<(u32, u32)>,
    raster_budget: Budget,
    memory_limit: u64,
    reopened: RefCell<Option<AnimatedExportProbe>>,
}

impl<'a, S: AsciiFrameSequence> VideoExportProducer<'a, S> {
    /// Creates a producer. `canvas` fixes the output size in pixels (default: the grid's raster
    /// size); `raster_budget` bounds each CPU raster; `memory_limit` bounds readback, conversion,
    /// packets and reopen canvases together.
    #[must_use]
    pub fn new(
        sequence: S,
        glyphs: &'a GlyphTable,
        container: AnimatedContainer,
        spec: SequenceExportSpec,
        canvas: Option<(u32, u32)>,
        raster_budget: Budget,
        memory_limit: u64,
    ) -> Self {
        Self {
            sequence: RefCell::new(sequence),
            glyphs,
            container,
            spec,
            canvas,
            raster_budget,
            memory_limit,
            reopened: RefCell::new(None),
        }
    }

    fn placement(&self, grid: (u32, u32)) -> Placement {
        let raster = (
            grid.0.saturating_mul(self.glyphs.cell_width()),
            grid.1.saturating_mul(self.glyphs.cell_height()),
        );
        let (width, height) = self.canvas.unwrap_or(raster);
        Placement {
            width,
            height,
            raster,
        }
    }

    fn rate(&self) -> Result<ExportFrameRate, ProduceError> {
        ExportFrameRate::new(self.spec.frame_rate.0, self.spec.frame_rate.1)
            .map_err(|error| ProduceError::Failed(Box::new(VideoExportError::Encoder(error))))
    }

    fn probe_limits(&self, frames: u64) -> ProbeLimits {
        ProbeLimits {
            max_frames: frames,
            max_canvas_bytes: self.memory_limit,
        }
    }
}

struct RasterSource<'s, S> {
    sequence: &'s mut S,
    glyphs: &'s GlyphTable,
    budget: Budget,
    cancel: &'s CancellationToken,
    placement: Placement,
    grid: (u32, u32),
}

impl<S: AsciiFrameSequence> VideoFrameSource for RasterSource<'_, S> {
    fn frame_count(&self) -> u64 {
        self.sequence.frame_count()
    }

    fn render_rgba(&mut self, index: u64, out: &mut [u8]) -> Result<(), String> {
        let frame = self
            .sequence
            .frame(index, self.cancel)
            .map_err(|error| format!("frame {index}: {error}"))?;
        if (frame.size().columns(), frame.size().rows()) != self.grid {
            return Err(format!("frame {index} changed the exported grid"));
        }
        let raster = rasterize_static(&frame, self.glyphs, &self.budget, self.cancel)
            .map_err(|error| format!("frame {index} rasterization: {error}"))?;
        blit_centered(&raster_view(&raster), self.placement, out);
        Ok(())
    }
}

struct RasterView<'a> {
    width: u32,
    height: u32,
    pixels: &'a [u8],
}

fn raster_view(raster: &crate::cpu_raster::StaticRaster) -> RasterView<'_> {
    RasterView {
        width: raster.width(),
        height: raster.height(),
        pixels: raster.pixels(),
    }
}

/// Copies `raster` centered onto an opaque-black canvas, cropping what does not fit.
fn blit_centered(raster: &RasterView<'_>, placement: Placement, out: &mut [u8]) {
    for pixel in out.as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&[0, 0, 0, 255]);
    }
    let offset = |canvas: u32, image: u32| (i64::from(canvas) - i64::from(image)) / 2;
    let (dx, dy) = (
        offset(placement.width, raster.width),
        offset(placement.height, raster.height),
    );
    let canvas_row = placement.width as usize * 4;
    for y in 0..raster.height {
        let target_y = i64::from(y) + dy;
        if target_y < 0 || target_y >= i64::from(placement.height) {
            continue;
        }
        let first_x = (-dx).max(0);
        let last_x = (i64::from(placement.width) - dx).min(i64::from(raster.width));
        if first_x >= last_x {
            continue;
        }
        let source_row = y as usize * raster.width as usize * 4;
        let source =
            &raster.pixels[source_row + first_x as usize * 4..source_row + last_x as usize * 4];
        let start = target_y as usize * canvas_row + (first_x + dx) as usize * 4;
        out[start..start + source.len()].copy_from_slice(source);
    }
}

enum Muxer<W: io::Write> {
    Gif(GifMuxer<W>),
    Apng(ApngMuxer<W>),
}

struct AnimatedTarget<'s, 'c> {
    muxer: Muxer<&'s mut dyn ExportSink>,
    rate: ExportFrameRate,
    limits: ProbeLimits,
    cancel: &'c CancellationToken,
    container: AnimatedContainer,
    reopened: Option<AnimatedExportProbe>,
}

fn reopen_staged(
    sink: &mut dyn ExportSink,
    container: AnimatedContainer,
    rate: ExportFrameRate,
    limits: &ProbeLimits,
    cancel: &CancellationToken,
) -> Result<AnimatedExportProbe, String> {
    sink.seek(SeekFrom::Start(0))
        .map_err(|error| format!("cannot rewind staged output: {error}"))?;
    match container {
        AnimatedContainer::Gif => probe_gif(io::BufReader::new(sink), rate, limits, cancel),
        AnimatedContainer::Apng => probe_apng(sink, rate, limits, cancel),
    }
    .map_err(|error| error.to_string())
}

fn probe_to_video(probe: &AnimatedExportProbe, rate: ExportFrameRate) -> VideoProbe {
    let time_base = if probe.timeline_exact {
        rate.time_base()
    } else {
        // The stored delays do not express the requested timeline exactly.
        EncodeTimeBase {
            numerator: 0,
            denominator: 1,
        }
    };
    VideoProbe {
        width: probe.width,
        height: probe.height,
        time_base,
        frame_count: probe.frame_count,
        last_pts: probe.frame_count.saturating_sub(1),
        decoded_sample_pts: (0..probe.frame_count).collect(),
        decoded_sample_rgb_sha256: probe
            .frame_rgb_sha256
            .iter()
            .enumerate()
            .map(|(index, digest)| (index as u64, *digest))
            .collect(),
    }
}

impl VideoTarget for AnimatedTarget<'_, '_> {
    fn write_packet(&mut self, packet: &EncodedPacket) -> io::Result<()> {
        match &mut self.muxer {
            Muxer::Gif(muxer) => muxer.write_packet(packet),
            Muxer::Apng(muxer) => muxer.write_packet(packet),
        }
    }

    fn finalize(&mut self) -> io::Result<()> {
        match &mut self.muxer {
            Muxer::Gif(muxer) => muxer.finish(),
            Muxer::Apng(muxer) => muxer.finish(),
        }
    }

    fn reopen(&mut self) -> Result<VideoProbe, String> {
        let sink: &mut dyn ExportSink = match &mut self.muxer {
            Muxer::Gif(muxer) => &mut **muxer.get_mut(),
            Muxer::Apng(muxer) => &mut **muxer.get_mut(),
        };
        let probe = reopen_staged(sink, self.container, self.rate, &self.limits, self.cancel)?;
        let video = probe_to_video(&probe, self.rate);
        self.reopened = Some(probe);
        Ok(video)
    }

    fn abort(&mut self) {
        // The transaction discards the staged file; nothing here outlives it.
        self.reopened = None;
    }
}

fn video_error(error: VideoExportError) -> ProduceError {
    match error {
        VideoExportError::Canceled => ProduceError::Cancelled,
        other => ProduceError::Failed(Box::new(other)),
    }
}

impl<S: AsciiFrameSequence> ExportProducer for VideoExportProducer<'_, S> {
    fn target(&self) -> TargetKind {
        TargetKind::Video
    }

    fn produce(
        &self,
        out: &mut dyn ExportSink,
        cancel: &CancellationToken,
    ) -> Result<ProducedMetadata, ProduceError> {
        let mode = self.container.mode();
        let capabilities = video_encoder_capabilities();
        let (numerator, denominator) = self.spec.frame_rate;
        capabilities
            .check(&mode)
            .and_then(|()| capabilities.check_frame_rate(mode.container, numerator, denominator))
            .map_err(|error| video_error(VideoExportError::Capability(error)))?;
        let rate = self.rate()?;
        let mut sequence = self.sequence.borrow_mut();
        let grid = sequence.grid();
        let frames = sequence.frame_count();
        let placement = self.placement(grid);
        let (width, height) = (placement.width, placement.height);
        let invalid = |why: &'static str| video_error(VideoExportError::InvalidPixelFormat(why));
        if width == 0 || height == 0 {
            return Err(invalid("the export canvas is empty"));
        }
        let muxer = match self.container {
            AnimatedContainer::Gif => GifMuxer::new(out, width, height, frames).map(Muxer::Gif),
            AnimatedContainer::Apng => {
                ApngMuxer::new(out, width, height, frames, rate).map(Muxer::Apng)
            }
        }
        .map_err(|_| invalid("the container cannot hold this canvas or frame count"))?;
        let limits = self.probe_limits(frames);
        let mut target = AnimatedTarget {
            muxer,
            rate,
            limits,
            cancel,
            container: self.container,
            reopened: None,
        };
        let request = VideoExportRequest {
            mode,
            width,
            height,
            fps_numerator: numerator,
            fps_denominator: denominator,
            build_settings: format!(
                "{} {}; {}x{} px; {numerator}/{denominator} fps; ascii-media {}",
                mode.container.name(),
                mode.codec.name(),
                width,
                height,
                env!("CARGO_PKG_VERSION")
            ),
            font_density_note: format!(
                "Font {} baked at {}x{} px cells over a {}x{} grid.",
                hex(self.glyphs.fingerprint()),
                self.glyphs.cell_width(),
                self.glyphs.cell_height(),
                grid.0,
                grid.1
            ),
            budget: VideoExportBudget {
                max_in_flight_frames: 4,
                max_packet_bytes: u64::from(width) * u64::from(height) * 4 + (1 << 16),
            },
        };
        let mut source = RasterSource {
            sequence: &mut *sequence,
            glyphs: self.glyphs,
            budget: self.raster_budget,
            cancel,
            placement,
            grid,
        };
        let ledger = ByteLedger::new(self.memory_limit);
        let container = self.container;
        let receipt = export_video(
            &request,
            &capabilities,
            |_, width, height| {
                Ok(match container {
                    AnimatedContainer::Gif => {
                        AnimatedEncoder::Gif(GifFrameEncoder::new(width, height, rate)?)
                    }
                    AnimatedContainer::Apng => {
                        AnimatedEncoder::Apng(ApngFrameEncoder::new(width, height, rate)?)
                    }
                })
            },
            &mut source,
            &mut target,
            &ledger,
            cancel,
        )
        .map_err(video_error)?;
        *self.reopened.borrow_mut() = target.reopened.take();
        let mut limitations = self.spec.limitations.clone();
        limitations.push(receipt.notice.to_owned());
        limitations.push(format!("Audio: {}.", receipt.audio_behavior));
        limitations.push(self.container.note().to_owned());
        limitations.push(receipt.font_density_note.clone());
        limitations.extend(placement.note());
        Ok(ProducedMetadata {
            source_digest: self.spec.source_digest,
            font_fingerprint: Some(*self.glyphs.fingerprint()),
            grid: Some(grid),
            algorithm: format!(
                "{}; CPU glyph raster; {}",
                self.spec.algorithm, receipt.build_settings
            ),
            backend: self.container.backend().to_owned(),
            limitations,
        })
    }

    fn validate(
        &self,
        file: &mut File,
        _metadata: &ProducedMetadata,
        cancel: &CancellationToken,
    ) -> Result<ValidationReport, String> {
        let expected = self
            .reopened
            .borrow()
            .clone()
            .ok_or("the export was not reopened during production")?;
        let rate = ExportFrameRate::new(self.spec.frame_rate.0, self.spec.frame_rate.1)
            .map_err(|error| error.to_string())?;
        let limits = self.probe_limits(expected.frame_count);
        let probe = match self.container {
            AnimatedContainer::Gif => {
                probe_gif(io::BufReader::new(&mut *file), rate, &limits, cancel)
            }
            AnimatedContainer::Apng => probe_apng(&mut *file, rate, &limits, cancel),
        }
        .map_err(|error| error.to_string())?;
        if probe != expected || !probe.timeline_exact || !probe.loops_forever {
            return Err("the staged video differs from the verified encode".to_owned());
        }
        Ok(ValidationReport {
            reader: match self.container {
                AnimatedContainer::Gif => "gif 0.14.0 decoder",
                AnimatedContainer::Apng => "png 0.18.0 APNG decoder",
            },
            detail: format!(
                "{} frames of {}x{} px decoded; every picture matches the encoder's \
                 reconstruction and the timeline matches {}/{} fps exactly{}",
                probe.frame_count,
                probe.width,
                probe.height,
                self.spec.frame_rate.0,
                self.spec.frame_rate.1,
                if self.container == AnimatedContainer::Gif {
                    " (10 ms GIF delay steps)"
                } else {
                    ""
                }
            ),
        })
    }
}

/// The shipped encoder selected for a container.
enum AnimatedEncoder {
    Gif(GifFrameEncoder),
    Apng(ApngFrameEncoder),
}

impl FrameEncoder for AnimatedEncoder {
    fn time_base(&self) -> EncodeTimeBase {
        match self {
            Self::Gif(encoder) => encoder.time_base(),
            Self::Apng(encoder) => encoder.time_base(),
        }
    }

    fn send_frame(&mut self, frame: EncodeFrame) -> Result<SendOutcome, EncoderFailure> {
        match self {
            Self::Gif(encoder) => encoder.send_frame(frame),
            Self::Apng(encoder) => encoder.send_frame(frame),
        }
    }

    fn finish_input(&mut self) -> Result<(), EncoderFailure> {
        match self {
            Self::Gif(encoder) => encoder.finish_input(),
            Self::Apng(encoder) => encoder.finish_input(),
        }
    }

    fn receive_packet(&mut self) -> Result<ReceiveOutcome, EncoderFailure> {
        match self {
            Self::Gif(encoder) => encoder.receive_packet(),
            Self::Apng(encoder) => encoder.receive_packet(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blit_centers_crops_and_pads() {
        let raster = RasterView {
            width: 2,
            height: 1,
            pixels: &[1, 1, 1, 255, 2, 2, 2, 255],
        };
        let mut out = vec![9; 4 * 4]; // 4x1 canvas, RGBA8
        blit_centered(
            &raster,
            Placement {
                width: 4,
                height: 1,
                raster: (2, 1),
            },
            &mut out,
        );
        assert_eq!(
            out,
            [0, 0, 0, 255, 1, 1, 1, 255, 2, 2, 2, 255, 0, 0, 0, 255]
        );
        let mut cropped = vec![9; 4];
        blit_centered(
            &raster,
            Placement {
                width: 1,
                height: 1,
                raster: (2, 1),
            },
            &mut cropped,
        );
        assert_eq!(cropped, [1, 1, 1, 255]);
    }
}
