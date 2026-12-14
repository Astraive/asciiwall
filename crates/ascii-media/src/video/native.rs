use ascii_core::{
    AlphaMode, BudgetKind, CancellationToken, ColorDescription, ColorPrimaries, Error,
    MalformedReason,
    PixelChannels, TransferFunction, UnsupportedReason,
};

use std::sync::Arc;

use crate::{DecodeLimits, DecodedFrame, decoded_frame::DecodedFrameData, resources::DecodePermit};

use super::{
    INVALID_DATA, RASTER_LIMIT, VideoColorMatrix, VideoColorRange, VideoDecodeLimits,
    VideoFrameMetadata, VideoSourceColor, VideoStreamMetadata, charge, check_cancel,
    input::{IvpInput, Record, output_bytes, pixel_count, zeroed},
    lifecycle::Leases,
    process::{CONTROL_BYTES, MIN_WORKER_BYTES, Snapshot, UNAVAILABLE, Worker, page_bytes},
};

pub(super) const RECEIVE: u8 = 1;
pub(super) const SEND: u8 = 2;
pub(super) const COPY: u8 = 3;
pub(super) const END_INPUT: u8 = 4;
pub(super) const REWIND: u8 = 5;
pub(super) const INIT_LEN: usize = 12;
pub(super) const META_LEN: usize = 20;

pub(super) struct Native {
    worker: Worker,
    input: IvpInput,
}

pub(super) enum ReadResult {
    Frame(VideoFrameMetadata),
    NeedInput,
    Eof,
}

impl Native {
    pub(super) fn open(
        input: IvpInput,
        limits: &VideoDecodeLimits,
        cancel: &CancellationToken,
        decode_permit: DecodePermit,
        launch: impl FnOnce(&Snapshot, usize, &CancellationToken, Leases) -> Result<Worker, Error>,
    ) -> Result<Self, Error> {
        check_cancel(cancel)?;
        let cap = worker_bytes(limits)?;
        let permit = limits.decode.resources.try_reserve_memory(cap)?;
        let memory_limit = usize::try_from(cap - CONTROL_BYTES).map_err(|_| Error::SizeOverflow)?;
        let mut worker = launch(
            &input.snapshot,
            memory_limit,
            cancel,
            Leases {
                _snapshot: Arc::clone(&input.permit),
                _memory: permit,
                _decode: decode_permit,
            },
        )?;
        let mut init = [0; INIT_LEN];
        init[..4].copy_from_slice(b"AV01");
        init[4..8].copy_from_slice(&limits.decode.max_width.to_le_bytes());
        init[8..12].copy_from_slice(&limits.decode.max_height.to_le_bytes());
        worker.request(&init, cancel)?;
        expect_ok(&mut worker, cancel)?;
        worker.finish_startup()?;
        Ok(Self { worker, input })
    }

    pub(super) fn record(&self, start: usize) -> Result<Option<Record>, Error> {
        self.input.record(start)
    }

    pub(super) fn receive(&mut self, cancel: &CancellationToken) -> Result<ReadResult, Error> {
        self.worker.request(&[RECEIVE], cancel)?;
        match response(&mut self.worker, cancel)? {
            1 => {
                let mut metadata = [0; META_LEN];
                self.worker.read(&mut metadata, cancel)?;
                Ok(ReadResult::Frame(decode_metadata(
                    metadata,
                    self.input.metadata,
                )?))
            }
            2 => Ok(ReadResult::NeedInput),
            3 => Ok(ReadResult::Eof),
            code => Err(worker_error(&self.worker, code)),
        }
    }

    pub(super) fn send(&mut self, record: Record, cancel: &CancellationToken) -> Result<(), Error> {
        let mut message = [0; 9];
        message[0] = SEND;
        message[1..].copy_from_slice(&(record.start as u64).to_le_bytes());
        self.worker.request(&message, cancel)?;
        expect_ok(&mut self.worker, cancel)
    }

    pub(super) fn end_input(&mut self, cancel: &CancellationToken) -> Result<(), Error> {
        self.worker.request(&[END_INPUT], cancel)?;
        expect_ok(&mut self.worker, cancel)
    }

    pub(super) fn rewind(&mut self, cancel: &CancellationToken) -> Result<(), Error> {
        self.worker.request(&[REWIND], cancel)?;
        expect_ok(&mut self.worker, cancel)
    }

    pub(super) fn copy_frame(
        &mut self,
        metadata: VideoFrameMetadata,
        limits: &DecodeLimits,
        work_left: &mut u64,
        cancel: &CancellationToken,
    ) -> Result<DecodedFrame, Error> {
        charge(work_left, pixel_count(self.input.metadata))?;
        let bytes = output_bytes(self.input.metadata)?;
        let permit = limits.resources.try_reserve_memory(bytes)?;
        let mut pixels = zeroed(usize::try_from(bytes).map_err(|_| Error::SizeOverflow)?)?;
        self.worker.request(&[COPY], cancel)?;
        expect_ok(&mut self.worker, cancel)?;
        self.worker.read(&mut pixels, cancel)?;
        expect_ok(&mut self.worker, cancel)?;
        let width = self.input.metadata.width;
        let height = self.input.metadata.height;
        DecodedFrame::new(
            DecodedFrameData {
                width,
                height,
                row_stride: width as usize * 3,
                channels: PixelChannels::Rgb,
                color: ColorDescription::srgb(AlphaMode::Opaque),
                pixels,
                memory_permit: permit,
            },
            &limits.budget,
            cancel,
        )
        .map(|frame| frame.with_video_metadata(metadata))
    }
}

pub(super) fn worker_bytes(limits: &VideoDecodeLimits) -> Result<u64, Error> {
    // Round down the job limit, not up: do not let kernel page accounting exceed the caller cap.
    let page = page_bytes(1)?;
    let cap = limits.decode.max_decoder_bytes / page * page;
    if cap < MIN_WORKER_BYTES {
        return Err(RASTER_LIMIT);
    }
    cap.checked_add(CONTROL_BYTES).ok_or(Error::SizeOverflow)
}

fn response(worker: &mut Worker, cancel: &CancellationToken) -> Result<u8, Error> {
    let mut byte = [0];
    worker.read(&mut byte, cancel)?;
    Ok(byte[0])
}

fn expect_ok(worker: &mut Worker, cancel: &CancellationToken) -> Result<(), Error> {
    match response(worker, cancel)? {
        0 => Ok(()),
        code => Err(worker_error(worker, code)),
    }
}

fn worker_error(worker: &Worker, code: u8) -> Error {
    #[cfg(any(test, feature = "worker-diagnostics"))]
    super::process::diagnostic("worker.protocol_error", "response", u32::from(code));
    let error = decode_error(code);
    if matches!(
        error,
        Error::AllocationFailed | Error::TemporarilyUnavailable
    ) && worker.failure() == RASTER_LIMIT
    {
        return RASTER_LIMIT;
    }
    error
}

pub(super) fn encode_error(error: Error) -> u8 {
    match error {
        Error::PermissionDenied => 4,
        Error::Malformed(_) => 5,
        Error::Unsupported(UnsupportedReason::UnsupportedFormat) => 6,
        Error::Unsupported(UnsupportedReason::PixelFormat) => 7,
        Error::Unsupported(UnsupportedReason::ColorDescription) => 8,
        Error::BudgetExceeded(BudgetKind::RasterBytes) => 9,
        Error::AllocationFailed => 10,
        Error::SizeOverflow => 11,
        _ => 12,
    }
}

fn decode_error(code: u8) -> Error {
    match code {
        4 => Error::PermissionDenied,
        5 => Error::Malformed(MalformedReason::InvalidEncodedData),
        6 => Error::Unsupported(UnsupportedReason::UnsupportedFormat),
        7 => Error::Unsupported(UnsupportedReason::PixelFormat),
        8 => Error::Unsupported(UnsupportedReason::ColorDescription),
        9 => RASTER_LIMIT,
        10 => Error::AllocationFailed,
        11 => Error::SizeOverflow,
        _ => UNAVAILABLE,
    }
}

pub(super) fn encode_metadata(metadata: VideoFrameMetadata) -> [u8; META_LEN] {
    let mut output = [0; META_LEN];
    output[..8].copy_from_slice(&metadata.pts.unwrap_or(i64::MIN).to_le_bytes());
    output[8..16].copy_from_slice(&metadata.duration.unwrap_or(0).to_le_bytes());
    output[16] = match metadata.source_color.matrix {
        VideoColorMatrix::Unspecified => 0,
        VideoColorMatrix::Bt470Bg => 1,
        VideoColorMatrix::Smpte170M => 2,
        VideoColorMatrix::Bt709 => 3,
    };
    output[17] = match metadata.source_color.range {
        VideoColorRange::Unspecified => 0,
        VideoColorRange::Limited => 1,
        VideoColorRange::Full => 2,
    };
    output[18] = u8::from(metadata.source_color.primaries == Some(ColorPrimaries::Srgb));
    output[19] = u8::from(metadata.source_color.transfer == Some(TransferFunction::Srgb));
    output
}

fn decode_metadata(
    bytes: [u8; META_LEN],
    stream: VideoStreamMetadata,
) -> Result<VideoFrameMetadata, Error> {
    let pts = i64::from_le_bytes(bytes[..8].try_into().map_err(|_| INVALID_DATA)?);
    let duration = i64::from_le_bytes(bytes[8..16].try_into().map_err(|_| INVALID_DATA)?);
    let matrix = match bytes[16] {
        0 => VideoColorMatrix::Unspecified,
        1 => VideoColorMatrix::Bt470Bg,
        2 => VideoColorMatrix::Smpte170M,
        3 => VideoColorMatrix::Bt709,
        _ => return Err(UNAVAILABLE),
    };
    let range = match bytes[17] {
        0 => VideoColorRange::Unspecified,
        1 => VideoColorRange::Limited,
        2 => VideoColorRange::Full,
        _ => return Err(UNAVAILABLE),
    };
    Ok(VideoFrameMetadata {
        pts: (pts != i64::MIN).then_some(pts),
        duration: (duration > 0).then_some(duration),
        time_base: stream.time_base,
        source_color: VideoSourceColor {
            matrix,
            range,
            primaries: (bytes[18] == 1).then_some(ColorPrimaries::Srgb),
            transfer: (bytes[19] == 1).then_some(TransferFunction::Srgb),
        },
        source_orientation: stream.orientation,
    })
}
