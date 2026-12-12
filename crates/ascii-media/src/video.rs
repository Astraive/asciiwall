//! Restricted CPU video decoding (`video-ffmpeg`, x86-64 Windows MSVC).
//!
//! Only version-zero IVF containing FFmpeg's native VP8 or VP9 decoder output in 8-bit
//! planar 4:2:0 is supported. Dimensions must stay at the dimensions declared by IVF.
//! AVI, MOV/MP4, Matroska/WebM, network inputs, audio, and hardware decoding are not supported.
//! The required native dependency is the repository's dynamic LGPL build from the
//! verified FFmpeg 9.1 release archive. It disables FFmpeg worker threads, protocols,
//! and networking, and enables the IVF demuxer, VP8/VP9 decoders, and their internal
//! dependencies. The application packages `ascii-media-video-worker.exe` and its three
//! FFmpeg DLLs beside its executable in a trusted application directory, not on PATH.
//! The build uses x64 `--toolchain=msvc`, shared avutil/avcodec/avformat, `--disable-all`,
//! `--disable-autodetect`, `--disable-network`, `--disable-protocols`, `--disable-hwaccels`,
//! `--disable-pthreads`, `--disable-w32threads`, `--disable-os2threads`, `--disable-x86asm`,
//! `--enable-demuxer=ivf`, `--enable-decoder=vp8,vp9`, `--enable-parser=vp9`, and
//! `--enable-bsf=vp9_superframe_split`. No parser is selected by the demuxer; the VP9
//! decoder uses its internal dependencies. `ffmpeg-sys-next =9.1.1` binds against the staged
//! headers/import libraries. Other FFmpeg builds are not supported.
//!
//! Windows atomically places the worker under a private-commit cap before it runs. This
//! does not establish SEC-005 filesystem/network confinement, bound physical memory
//! residency of DLL code, or imply that pagefile-backed bytes never reach disk. Caller
//! `ReadSeek` operations are synchronous and cannot be preempted; they are size-bounded
//! and polled for cancellation before and after each call. During native decode, the
//! parent can cancel and reap the entire worker. Work units meter admitted bytes, packets
//! and coded pixels, not CPU instructions or elapsed time.
//! Only unspecified, BT.601-family, and BT.709 matrix descriptions are admitted; source
//! range is preserved as metadata and normalized to full-range RGB. Untagged primaries
//! and transfer are assumed sRGB, unspecified matrix/range assume limited-range BT.601;
//! other tagged primaries/transfer are rejected, not tone-mapped.

mod input;
mod native;
mod process;
mod worker;

#[cfg(test)]
mod tests;

#[doc(hidden)]
pub use worker::run_worker as __run_worker;

use ascii_core::{BudgetKind, CancellationToken, Error, MalformedReason, RasterOrientation};

use crate::{DecodeLimits, DecodedFrame, ReadSeek, resources::DecodePermit};
use input::{IvpInput, Record};
use native::{Native, ReadResult};

/// Video codec selected by the restricted IVF stream header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoCodec {
    Vp8,
    Vp9,
}

/// Seconds per stream tick, expressed as a reduced positive fraction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoTimeBase {
    pub numerator: u32,
    pub denominator: u32,
}

/// Source YCbCr matrix reported by the codec, before conversion to RGB.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoColorMatrix {
    Unspecified,
    Bt470Bg,
    Smpte170M,
    Bt709,
}

/// Source YCbCr sample range, before conversion to full-range RGB.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoColorRange {
    Unspecified,
    Limited,
    Full,
}

/// Color information reported by the decoder, before normalization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoSourceColor {
    pub matrix: VideoColorMatrix,
    pub range: VideoColorRange,
    pub primaries: Option<ascii_core::ColorPrimaries>,
    pub transfer: Option<ascii_core::TransferFunction>,
}

/// Stable metadata from the admitted IVF header and records.
///
/// IVF does not declare a source color description or stream duration. Source color is
/// reported per output frame. Packet count and first packet PTS are not a frame count
/// or a presentation start time: some packets may contain invisible frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoStreamMetadata {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub time_base: VideoTimeBase,
    pub first_packet_pts: i64,
    pub packet_count: u32,
    pub orientation: RasterOrientation,
}

/// Timing and source metadata for one independently owned [`DecodedFrame`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoFrameMetadata {
    /// Codec presentation time in `time_base` ticks. No timestamp is synthesized.
    pub pts: Option<i64>,
    /// Duration in `time_base` ticks if present; IVF usually does not store this.
    pub duration: Option<i64>,
    pub time_base: VideoTimeBase,
    pub source_color: VideoSourceColor,
    pub source_orientation: RasterOrientation,
}

/// Ceilings for a decoder job from open through all reads, seeks and resets.
///
/// Share `decode.resources` with the rest of the job. Snapshot pages, worker commit cap,
/// and IPC allowance are reserved for the decoder lifetime. Frame pixels are separately
/// charged until their owner is dropped. For video `decode.max_decoder_bytes` is the worker's
/// private-commit cap (including runtime overhead), rounded down to a system page and subject
/// to an 8 MiB admission floor. The shared ledger enforces the aggregate of these reservations.
#[derive(Clone, Debug)]
pub struct VideoDecodeLimits {
    pub decode: DecodeLimits,
    pub max_packet_bytes: u32,
    /// Limits both admitted IVF records and packets submitted across the job lifetime.
    pub max_packets: u32,
    /// Maximum displayed frames processed across the job lifetime, including seek preroll.
    pub max_frames: u32,
}

/// A single video stream over an immutable snapshot of approved local or package asset bytes.
///
/// No path or URL is ever accepted or opened. The caller is responsible for selecting an
/// approved, readable, seekable source, such as an already opened local file or a bounded
/// package asset reader. This decoder never takes an OS desktop or GPU handle.
///
/// A runtime error or cancellation makes the decoder terminal and releases its active job
/// and temporary storage. Previously returned frames remain valid. A normal EOF is stable
/// but not terminal: the same decoder can seek or reset if its remaining budget permits.
pub struct VideoDecoder {
    metadata: VideoStreamMetadata,
    state: Result<Session, Error>,
}

struct Session<N: VideoIo = Native> {
    native: N,
    limits: VideoDecodeLimits,
    work_left: u64,
    packets_left: u32,
    frames_left: u32,
    pending_record: Option<Record>,
    backpressure: BackpressureState,
    packet_offset: usize,
    phase: Phase,
    seek_target: Option<i64>,
    _permit: DecodePermit,
}

#[derive(Default)]
struct BackpressureState {
    needs_output: bool,
}

impl BackpressureState {
    fn on_send(&mut self, accepted: bool) {
        self.needs_output = !accepted;
    }

    fn on_receive(&mut self, produced_frame: bool) -> Result<(), Error> {
        if produced_frame {
            self.needs_output = false;
            Ok(())
        } else if self.needs_output {
            Err(INVALID_DATA)
        } else {
            Ok(())
        }
    }

    fn reset(&mut self) {
        self.needs_output = false;
    }
}

trait VideoIo {
    fn record(&self, start: usize) -> Result<Option<Record>, Error>;
    fn receive(&mut self, cancel: &CancellationToken) -> Result<ReadResult, Error>;
    fn send(&mut self, record: Record, cancel: &CancellationToken) -> Result<bool, Error>;
    fn end_input(&mut self, cancel: &CancellationToken) -> Result<bool, Error>;
    fn rewind(&mut self, cancel: &CancellationToken) -> Result<(), Error>;
    fn copy_frame(
        &mut self,
        metadata: VideoFrameMetadata,
        limits: &DecodeLimits,
        work_left: &mut u64,
        cancel: &CancellationToken,
    ) -> Result<DecodedFrame, Error>;
}

impl VideoIo for Native {
    fn record(&self, start: usize) -> Result<Option<Record>, Error> {
        Native::record(self, start)
    }

    fn receive(&mut self, cancel: &CancellationToken) -> Result<ReadResult, Error> {
        Native::receive(self, cancel)
    }

    fn send(&mut self, record: Record, cancel: &CancellationToken) -> Result<bool, Error> {
        Native::send(self, record, cancel)
    }

    fn end_input(&mut self, cancel: &CancellationToken) -> Result<bool, Error> {
        Native::end_input(self, cancel)
    }

    fn rewind(&mut self, cancel: &CancellationToken) -> Result<(), Error> {
        Native::rewind(self, cancel)
    }

    fn copy_frame(
        &mut self,
        metadata: VideoFrameMetadata,
        limits: &DecodeLimits,
        work_left: &mut u64,
        cancel: &CancellationToken,
    ) -> Result<DecodedFrame, Error> {
        Native::copy_frame(self, metadata, limits, work_left, cancel)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Reading,
    EndPendingPacket,
    EndInput,
    Draining,
    Eof,
}

impl Phase {
    fn request_drain(&mut self, has_pending_packet: bool) {
        if *self == Self::Reading {
            *self = if has_pending_packet {
                Self::EndPendingPacket
            } else {
                Self::EndInput
            };
        }
    }

    fn packet_accepted(&mut self) {
        if *self == Self::EndPendingPacket {
            *self = Self::EndInput;
        }
    }
}

impl VideoDecoder {
    /// Admits and snapshots the bytes from the approved handle's current position to EOF.
    pub fn open(
        input: &mut dyn ReadSeek,
        limits: &VideoDecodeLimits,
        cancel: &CancellationToken,
    ) -> Result<Self, Error> {
        Self::open_with(input, limits, cancel, process::Worker::launch)
    }

    fn open_with(
        input: &mut dyn ReadSeek,
        limits: &VideoDecodeLimits,
        cancel: &CancellationToken,
        launch: impl FnOnce(
            &process::Snapshot,
            usize,
            &CancellationToken,
        ) -> Result<process::Worker, Error>,
    ) -> Result<Self, Error> {
        check_cancel(cancel)?;
        let decode = &limits.decode;
        if decode.max_width == 0
            || decode.max_height == 0
            || decode.max_encoded_bytes == 0
            || decode.max_decoder_bytes == 0
            || limits.max_packet_bytes == 0
            || limits.max_packets == 0
            || limits.max_frames == 0
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let permit = decode.resources.try_acquire_decode()?;
        let mut work_left = decode.budget.max_work_units();
        let inspected = IvpInput::snapshot(input, limits, &mut work_left, cancel)?;
        let metadata = inspected.metadata;
        let native = Native::open(inspected, limits, cancel, launch)?;
        cancel.commit_if_not_cancelled(|| Self {
            metadata,
            state: Ok(Session {
                native,
                limits: limits.clone(),
                work_left,
                packets_left: limits.max_packets,
                frames_left: limits.max_frames,
                pending_record: None,
                backpressure: BackpressureState::default(),
                packet_offset: input::FILE_HEADER,
                phase: Phase::Reading,
                seek_target: None,
                _permit: permit,
            }),
        })
    }

    #[must_use]
    pub const fn metadata(&self) -> VideoStreamMetadata {
        self.metadata
    }

    /// Receives the next displayable frame, automatically draining on input EOF.
    /// `Ok(None)` means the stream has been fully drained.
    pub fn next_frame(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<Option<DecodedFrame>, Error> {
        self.run(cancel, |session| session.next(cancel))
    }

    /// Stops reading new packets and completes any send already rejected for backpressure.
    /// Repeat until `Ok(None)`. Demuxing stays stopped until [`Self::seek`] or [`Self::reset`].
    pub fn drain(&mut self, cancel: &CancellationToken) -> Result<Option<DecodedFrame>, Error> {
        self.run(cancel, |session| session.drain(cancel))
    }

    /// Rewinds and flushes codec state. The next frame read decodes forward to the first
    /// presentation timestamp at or beyond `target_pts` in the stream time base.
    /// Preroll is charged to the same job budget; this is not indexed seeking.
    pub fn seek(&mut self, target_pts: i64, cancel: &CancellationToken) -> Result<(), Error> {
        self.run(cancel, |session| session.rewind(Some(target_pts), cancel))
    }

    /// Rewinds to the first frame, including frames without PTS, without refreshing any budget.
    pub fn reset(&mut self, cancel: &CancellationToken) -> Result<(), Error> {
        self.run(cancel, |session| session.rewind(None, cancel))
    }

    fn run<T>(
        &mut self,
        cancel: &CancellationToken,
        operation: impl FnOnce(&mut Session) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let session = self.state.as_mut().map_err(|err| *err)?;
        let result = check_cancel(cancel).and_then(|()| operation(session));
        let result = cancel
            .commit_if_not_cancelled(|| result)
            .and_then(|value| value);
        if let Err(err) = result {
            self.state = Err(err);
            return Err(err);
        }
        result
    }
}

impl<N: VideoIo> Session<N> {
    fn rewind(&mut self, target: Option<i64>, cancel: &CancellationToken) -> Result<(), Error> {
        charge(&mut self.work_left, 1)?;
        self.native.rewind(cancel)?;
        self.pending_record = None;
        self.packet_offset = input::FILE_HEADER;
        self.phase = Phase::Reading;
        self.backpressure.reset();
        self.seek_target = target;
        Ok(())
    }

    fn drain(&mut self, cancel: &CancellationToken) -> Result<Option<DecodedFrame>, Error> {
        self.phase.request_drain(self.pending_record.is_some());
        self.seek_target = None;
        self.next(cancel)
    }

    fn next(&mut self, cancel: &CancellationToken) -> Result<Option<DecodedFrame>, Error> {
        loop {
            check_cancel(cancel)?;
            if self.phase == Phase::Eof {
                return Ok(None);
            }
            match self.native.receive(cancel)? {
                ReadResult::Frame(metadata) => {
                    self.backpressure.on_receive(true)?;
                    self.frames_left = self.frames_left.checked_sub(1).ok_or(WORK_LIMIT)?;
                    if self
                        .seek_target
                        .is_some_and(|target| metadata.pts.is_none_or(|pts| pts < target))
                    {
                        // The next receive releases this frame before obtaining another one.
                        continue;
                    }
                    self.seek_target = None;
                    return self
                        .native
                        .copy_frame(metadata, &self.limits.decode, &mut self.work_left, cancel)
                        .map(Some);
                }
                ReadResult::Eof if self.phase == Phase::Draining => {
                    self.backpressure.on_receive(false)?;
                    self.phase = Phase::Eof;
                    return Ok(None);
                }
                ReadResult::NeedInput => self.backpressure.on_receive(false)?,
                ReadResult::Eof => {
                    self.backpressure.on_receive(false)?;
                    return Err(INVALID_DATA);
                }
            }
            if self.phase == Phase::Reading || self.phase == Phase::EndPendingPacket {
                if self.phase == Phase::EndPendingPacket && self.pending_record.is_none() {
                    return Err(INVALID_DATA);
                }
                let record = match self.pending_record {
                    Some(record) => record,
                    None => {
                        let Some(record) = self.native.record(self.packet_offset)? else {
                            self.phase = Phase::EndInput;
                            continue;
                        };
                        self.packets_left = self.packets_left.checked_sub(1).ok_or(WORK_LIMIT)?;
                        charge(&mut self.work_left, record.work)?;
                        self.pending_record = Some(record);
                        record
                    }
                };
                let accepted = self.native.send(record, cancel)?;
                self.backpressure.on_send(accepted);
                if accepted {
                    self.packet_offset = record.end;
                    self.pending_record = None;
                    self.phase.packet_accepted();
                }
                continue;
            }
            if self.phase != Phase::EndInput {
                // Once a null packet is accepted, receive cannot request another packet.
                return Err(INVALID_DATA);
            }
            let accepted = self.native.end_input(cancel)?;
            self.backpressure.on_send(accepted);
            if accepted {
                self.phase = Phase::Draining;
            }
        }
    }
}

const INVALID_DATA: Error = Error::Malformed(MalformedReason::InvalidEncodedData);
const WORK_LIMIT: Error = Error::BudgetExceeded(BudgetKind::WorkUnits);
const RASTER_LIMIT: Error = Error::BudgetExceeded(BudgetKind::RasterBytes);

fn check_cancel(cancel: &CancellationToken) -> Result<(), Error> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn charge(left: &mut u64, units: u64) -> Result<(), Error> {
    *left = left.checked_sub(units).ok_or(WORK_LIMIT)?;
    Ok(())
}
