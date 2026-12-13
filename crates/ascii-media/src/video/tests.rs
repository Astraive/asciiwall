use std::{
    collections::VecDeque,
    io::{Cursor, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr, thread,
};

use ascii_core::{AlphaMode, Budget, CancellationToken, Error, PixelChannels, RasterOrientation};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree},
        Threading::{CreateEventW, GetCurrentProcess, SetEvent, WaitForSingleObject},
    },
};

use crate::{DecodeLimits, DecodeResources, DecodedFrame, decoded_frame::DecodedFrameData};

use super::{
    BackpressureState, INVALID_DATA, Phase, RASTER_LIMIT, Session, VideoColorMatrix,
    VideoColorRange, VideoDecodeLimits, VideoDecoder, VideoFrameMetadata, VideoIo,
    VideoSourceColor, VideoTimeBase,
    input::{FILE_HEADER, Record},
    native::ReadResult,
    native::encode_error,
    process::{
        UNAVAILABLE, Worker, connect_to_parent, page_bytes, receive_probe, receive_snapshot,
    },
    worker::run_session,
};

#[test]
fn send_eagain_requires_output_before_packet_retry() {
    let mut state = BackpressureState::default();
    state.on_send(false);
    assert_eq!(state.on_receive(false), Err(INVALID_DATA));

    let mut state = BackpressureState::default();
    state.on_send(false);
    assert_eq!(state.on_receive(true), Ok(()));
    state.on_send(true);
    assert_eq!(state.on_receive(false), Ok(()));
}

#[test]
fn drain_eagain_and_reset_clear_progress_requirement() {
    let mut state = BackpressureState::default();
    state.on_send(false);
    assert_eq!(state.on_receive(true), Ok(()));
    state.on_send(true);
    assert_eq!(state.on_receive(false), Ok(()));

    state.on_send(false);
    state.reset();
    assert_eq!(state.on_receive(false), Ok(()));
}

#[test]
fn draining_after_backpressure_finishes_the_pending_packet() {
    let mut phase = Phase::Reading;
    let mut backpressure = BackpressureState::default();

    backpressure.on_send(false);
    assert_eq!(backpressure.on_receive(true), Ok(()));

    phase.request_drain(true);
    assert_eq!(phase, Phase::EndPendingPacket);
    phase.packet_accepted();
    assert_eq!(phase, Phase::EndInput);
}

#[test]
fn draining_without_a_pending_packet_starts_eof_drain() {
    let mut phase = Phase::Reading;
    phase.request_drain(false);
    assert_eq!(phase, Phase::EndInput);
}

const WORKER_BYTES: u64 = 32 * 1024 * 1024;
const TIMEOUT_MS: u32 = 10_000;

fn fixture() -> Cursor<Vec<u8>> {
    // First keyframe of the synthetic monochrome VP8 IVF fixture in tests/video_decode.rs.
    let encoded = b"b002009d012a12000a003e6d2c9145a422a19804004006c4b480003d900000fefb9cc000";
    let mut bytes = Vec::from(
        b"DKIF\0\0\x20\0VP80\x12\0\x0a\0\x30\x75\0\0\xe9\x03\0\0\x01\0\0\0\0\0\0\0".as_slice(),
    );
    bytes.extend_from_slice(&((encoded.len() / 2) as u32).to_le_bytes());
    bytes.extend_from_slice(&3u64.to_le_bytes());
    bytes.extend(
        encoded
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()),
    );
    Cursor::new(bytes)
}

fn limits() -> VideoDecodeLimits {
    VideoDecodeLimits {
        decode: DecodeLimits::new(
            Budget::new(0, WORKER_BYTES * 2, 100_000),
            DecodeResources::new(1, WORKER_BYTES * 2),
            128,
            128,
            10_000,
            WORKER_BYTES,
        ),
        max_packet_bytes: 1_000,
        max_packets: 20,
        max_frames: 20,
    }
}

fn scripted_frame(pts: i64) -> VideoFrameMetadata {
    VideoFrameMetadata {
        pts: Some(pts),
        duration: Some(1),
        time_base: VideoTimeBase {
            numerator: 1,
            denominator: 30,
        },
        source_color: VideoSourceColor {
            matrix: VideoColorMatrix::Unspecified,
            range: VideoColorRange::Unspecified,
            primaries: None,
            transfer: None,
        },
        source_orientation: RasterOrientation::TopDown,
    }
}

// Injects bounded transport outcomes into Session; this is state-machine coverage, not codec evidence.
struct ScriptedIo {
    receives: VecDeque<ReadResult>,
    sends: VecDeque<bool>,
    eof_sends: VecDeque<bool>,
    sent_offsets: Vec<usize>,
    eof_send_count: usize,
    rewinds: usize,
    cancel_on_send: bool,
}

impl ScriptedIo {
    fn drain_interleaving() -> Self {
        Self {
            receives: VecDeque::from([
                ReadResult::NeedInput,
                ReadResult::Frame(scripted_frame(10)),
                ReadResult::NeedInput,
                ReadResult::Frame(scripted_frame(20)),
                ReadResult::NeedInput,
                ReadResult::Eof,
            ]),
            sends: VecDeque::from([false, true]),
            eof_sends: VecDeque::from([true]),
            sent_offsets: Vec::new(),
            eof_send_count: 0,
            rewinds: 0,
            cancel_on_send: false,
        }
    }

    fn reset_interleaving() -> Self {
        Self {
            receives: VecDeque::from([
                ReadResult::NeedInput,
                ReadResult::Frame(scripted_frame(10)),
            ]),
            sends: VecDeque::from([false]),
            eof_sends: VecDeque::new(),
            sent_offsets: Vec::new(),
            eof_send_count: 0,
            rewinds: 0,
            cancel_on_send: false,
        }
    }

    fn cancel_on_send() -> Self {
        Self {
            receives: VecDeque::from([ReadResult::NeedInput]),
            sends: VecDeque::from([false]),
            eof_sends: VecDeque::new(),
            sent_offsets: Vec::new(),
            eof_send_count: 0,
            rewinds: 0,
            cancel_on_send: true,
        }
    }
}

impl VideoIo for ScriptedIo {
    fn record(&self, start: usize) -> Result<Option<Record>, Error> {
        Ok((start == FILE_HEADER).then_some(Record {
            start,
            end: FILE_HEADER + 13,
            size: 1,
            pts: 10,
            work: 1,
        }))
    }

    fn receive(&mut self, _: &CancellationToken) -> Result<ReadResult, Error> {
        self.receives.pop_front().ok_or(UNAVAILABLE)
    }

    fn send(&mut self, record: Record, cancel: &CancellationToken) -> Result<bool, Error> {
        self.sent_offsets.push(record.start);
        if self.cancel_on_send {
            self.cancel_on_send = false;
            cancel.cancel();
        }
        self.sends.pop_front().ok_or(UNAVAILABLE)
    }

    fn end_input(&mut self, _: &CancellationToken) -> Result<bool, Error> {
        self.eof_send_count += 1;
        self.eof_sends.pop_front().ok_or(UNAVAILABLE)
    }

    fn rewind(&mut self, _: &CancellationToken) -> Result<(), Error> {
        self.rewinds += 1;
        self.receives =
            VecDeque::from([ReadResult::NeedInput, ReadResult::Frame(scripted_frame(30))]);
        self.sends = VecDeque::from([true]);
        self.eof_sends = VecDeque::from([true]);
        Ok(())
    }

    fn copy_frame(
        &mut self,
        metadata: VideoFrameMetadata,
        limits: &DecodeLimits,
        _: &mut u64,
        cancel: &CancellationToken,
    ) -> Result<DecodedFrame, Error> {
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(18 * 10 * 3)
            .map_err(|_| Error::AllocationFailed)?;
        pixels.resize(18 * 10 * 3, 0);
        let permit = limits
            .resources
            .try_reserve_memory(pixels.capacity() as u64)?;
        DecodedFrame::new(
            DecodedFrameData {
                width: 18,
                height: 10,
                row_stride: 18 * 3,
                channels: PixelChannels::Rgb,
                alpha: AlphaMode::Opaque,
                pixels,
                memory_permit: permit,
            },
            &limits.budget,
            cancel,
        )
        .map(|frame| frame.with_video_metadata(metadata))
    }
}

fn scripted_session(native: ScriptedIo) -> Session<ScriptedIo> {
    scripted_session_with_limits(native, limits())
}

fn scripted_session_with_limits(
    native: ScriptedIo,
    limits: VideoDecodeLimits,
) -> Session<ScriptedIo> {
    let work_left = limits.decode.budget.max_work_units();
    let permit = limits.decode.resources.try_acquire_decode().unwrap();
    Session {
        native,
        limits: limits.clone(),
        work_left,
        packets_left: limits.max_packets,
        frames_left: limits.max_frames,
        pending_record: None,
        backpressure: BackpressureState::default(),
        packet_offset: FILE_HEADER,
        phase: Phase::Reading,
        seek_target: None,
        _permit: permit,
    }
}

#[test]
fn session_drain_after_send_eagain_retries_pending_packet_before_eof() {
    let cancel = CancellationToken::new();
    let mut session = scripted_session(ScriptedIo::drain_interleaving());

    let first = session.next(&cancel).unwrap().unwrap();
    assert_eq!(first.video_metadata().unwrap().pts, Some(10));
    assert!(session.pending_record.is_some());
    assert_eq!(session.packet_offset, FILE_HEADER);
    drop(first);

    let second = session.drain(&cancel).unwrap().unwrap();
    assert_eq!(second.video_metadata().unwrap().pts, Some(20));
    assert_eq!(session.phase, Phase::EndInput);
    assert!(session.pending_record.is_none());
    assert_eq!(session.packet_offset, FILE_HEADER + 13);
    assert_eq!(session.packets_left, 19);
    assert_eq!(
        session.native.sent_offsets.as_slice(),
        &[FILE_HEADER, FILE_HEADER],
    );
    drop(second);

    assert!(session.drain(&cancel).unwrap().is_none());
    assert_eq!(session.phase, Phase::Eof);
    assert_eq!(session.native.eof_send_count, 1);
}

#[test]
fn session_reset_releases_pending_packet_and_resumes_valid_decode() {
    let cancel = CancellationToken::new();
    let mut session = scripted_session(ScriptedIo::reset_interleaving());

    let before_reset = session.next(&cancel).unwrap().unwrap();
    assert!(session.pending_record.is_some());
    assert_eq!(session.phase, Phase::Reading);
    drop(before_reset);

    session.rewind(None, &cancel).unwrap();
    assert!(session.pending_record.is_none());
    assert_eq!(session.phase, Phase::Reading);
    assert_eq!(session.packet_offset, FILE_HEADER);

    let after_reset = session.next(&cancel).unwrap().unwrap();
    assert_eq!(after_reset.video_metadata().unwrap().pts, Some(30));
    assert!(session.pending_record.is_none());
    assert_eq!(session.packet_offset, FILE_HEADER + 13);
    assert_eq!(session.native.rewinds, 1);
    assert_eq!(
        session.native.sent_offsets.as_slice(),
        &[FILE_HEADER, FILE_HEADER],
    );
}

#[test]
fn session_cancellation_releases_pending_decode_ownership() {
    let limits = limits();
    let resources = limits.decode.resources.clone();
    let mut session = scripted_session_with_limits(ScriptedIo::cancel_on_send(), limits);
    let cancel = CancellationToken::new();

    assert!(matches!(session.next(&cancel), Err(Error::Cancelled)));
    assert!(session.pending_record.is_some());

    drop(session);
    assert_eq!(resources.active_decodes(), 0);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
}

fn backpressure_fixture() -> Cursor<Vec<u8>> {
    const PACKETS: u32 = 16;
    let original = fixture().into_inner();
    let packet = &original[FILE_HEADER + 12..];
    let mut bytes = original[..FILE_HEADER].to_vec();
    bytes[24..28].copy_from_slice(&PACKETS.to_le_bytes());
    for pts in 0..PACKETS {
        bytes.extend_from_slice(&(packet.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&u64::from(pts).to_le_bytes());
        bytes.extend_from_slice(packet);
    }
    Cursor::new(bytes)
}

// Drive the real worker protocol out of Session's usual receive-before-send order.
// Record exactly the accounting and pending state that Session would have after EAGAIN.
fn fill_native_until_backpressure(decoder: &mut VideoDecoder, cancel: &CancellationToken) -> i64 {
    let session = decoder.state.as_mut().unwrap();
    for _ in 0..16 {
        let record = session
            .native
            .record(session.packet_offset)
            .unwrap()
            .unwrap();
        session.packets_left = session.packets_left.checked_sub(1).unwrap();
        super::charge(&mut session.work_left, record.work).unwrap();
        session.pending_record = Some(record);
        let accepted = session.native.send(record, cancel).unwrap();
        session.backpressure.on_send(accepted);
        if !accepted {
            assert!(record.pts > 0);
            return record.pts;
        }
        session.packet_offset = record.end;
        session.pending_record = None;
    }
    panic!("bounded native sends did not reach EAGAIN");
}

#[test]
fn native_worker_pending_packet_survives_drain_and_is_discarded_by_reset_and_cancel() {
    let cancel = CancellationToken::new();
    let mut limits = limits();
    limits.max_packets = 64;
    limits.max_frames = 64;
    let mut decoder = VideoDecoder::open(&mut backpressure_fixture(), &limits, &cancel).unwrap();
    let pending_pts = fill_native_until_backpressure(&mut decoder, &cancel);

    // Drain must return every accepted packet and the rejected packet exactly once,
    // and must not read the later records after the pending packet is accepted.
    let mut pts = Vec::new();
    for _ in 0..=16 {
        match decoder.drain(&cancel).unwrap() {
            Some(frame) => pts.push(frame.video_metadata().unwrap().pts.unwrap()),
            None => break,
        }
    }
    assert_eq!(pts, (0..=pending_pts).collect::<Vec<_>>());
    assert!(decoder.drain(&cancel).unwrap().is_none());
    assert!(decoder.next_frame(&cancel).unwrap().is_none());

    decoder.reset(&cancel).unwrap();
    let reset_pending = fill_native_until_backpressure(&mut decoder, &cancel);
    assert_eq!(reset_pending, pending_pts);
    decoder.reset(&cancel).unwrap();
    for pts in 0..3 {
        let frame = decoder.next_frame(&cancel).unwrap().unwrap();
        assert_eq!(frame.video_metadata().unwrap().pts, Some(pts));
    }

    decoder.reset(&cancel).unwrap();
    fill_native_until_backpressure(&mut decoder, &cancel);
    cancel.cancel();
    assert_eq!(decoder.next_frame(&cancel).err(), Some(Error::Cancelled));
    assert_eq!(limits.decode.resources.active_decodes(), 0);
    assert_eq!(limits.decode.resources.cpu_bytes_in_use(), 0);
    assert_eq!(
        decoder.next_frame(&CancellationToken::new()).err(),
        Some(Error::Cancelled)
    );
}

fn open_probe(
    limits: &VideoDecodeLimits,
    token: &CancellationToken,
    deny_commit: bool,
) -> (VideoDecoder, OwnedHandle, OwnedHandle) {
    // SAFETY: an unnamed manual-reset event created solely for this test.
    let ready = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    assert!(!ready.is_null());
    let ready = unsafe { OwnedHandle::from_raw_handle(ready) };
    let mut process = None;
    let decoder =
        VideoDecoder::open_with(&mut fixture(), limits, token, |snapshot, cap, cancel| {
            let (worker, handle) =
                Worker::launch_probe(snapshot, cap, cancel, &ready, deny_commit)?;
            process = Some(handle);
            Ok(worker)
        })
        .unwrap();
    (decoder, ready, process.unwrap())
}

fn wait(handle: &OwnedHandle, milliseconds: u32) -> u32 {
    // SAFETY: the owned event or process stays open for the duration of the wait.
    unsafe { WaitForSingleObject(handle.as_raw_handle(), milliseconds) }
}

fn assert_reaped(process: &OwnedHandle, limits: &VideoDecodeLimits) {
    assert_eq!(
        wait(process, 0),
        WAIT_OBJECT_0,
        "worker not reaped before returning"
    );
    assert_eq!(limits.decode.resources.cpu_bytes_in_use(), 0);
    assert_eq!(limits.decode.resources.active_decodes(), 0);
}

#[test]
fn public_decoder_cancellation_releases_resources_while_decoder_remains_alive() {
    let token = CancellationToken::new();
    let limits = limits();
    let (mut decoder, ready, process) = open_probe(&limits, &token, false);
    assert_eq!(wait(&process, 0), WAIT_TIMEOUT);
    thread::scope(|scope| {
        let control = scope.spawn(|| {
            let entered = wait(&ready, TIMEOUT_MS);
            let live = wait(&process, 0);
            token.cancel(); // Also wake the test if the codec callback was never entered.
            (entered, live)
        });
        let result = decoder.next_frame(&token).err();
        assert_eq!(control.join().unwrap(), (WAIT_OBJECT_0, WAIT_TIMEOUT));
        assert_eq!(result, Some(Error::Cancelled));
    });
    assert_eq!(
        wait(&process, 0),
        WAIT_OBJECT_0,
        "worker not reaped before returning"
    );
    assert_eq!(limits.decode.resources.cpu_bytes_in_use(), 0);
    assert_eq!(
        limits.decode.resources.active_decodes(),
        0,
        "VideoDecoder::run must drop its Session permit on cancellation while the public decoder remains alive"
    );
    assert_eq!(
        decoder.next_frame(&CancellationToken::new()).err(),
        Some(Error::Cancelled)
    );
}

#[test]
fn boundary_contract_private_job_commit_denial_reaps_worker() {
    let result = private_job_commit_denial();
    eprintln!("Private job commit denial reported as {result:?}");
}

#[test]
#[ignore = "hard-limit completion packets are best-effort; run for positive Windows host evidence"]
fn observe_private_job_limit_packet() {
    assert_eq!(
        private_job_commit_denial(),
        RASTER_LIMIT,
        "Windows did not report an observable private job limit event"
    );
}

fn private_job_commit_denial() -> Error {
    let token = CancellationToken::new();
    let limits = limits();
    let (mut decoder, denied, process) = open_probe(&limits, &token, true);
    // The probe sends generic AllocationFailed, not RasterBytes. The only way for that
    // response to be promoted is a real hard-memory message on the private job port.
    let result = decoder.next_frame(&token).err();
    assert_eq!(
        wait(&denied, 0),
        WAIT_OBJECT_0,
        "codec did not observe a kernel commit denial"
    );
    assert_reaped(&process, &limits);
    let error = result.expect("commit denial returned a successful decode result");
    assert!(
        matches!(error, Error::AllocationFailed | RASTER_LIMIT),
        "unexpected commit denial outcome: {error:?}"
    );
    assert_eq!(decoder.next_frame(&token).err(), Some(error));
    let (decoder, _, process) = open_probe(&limits, &token, false);
    drop(decoder);
    assert_reaped(&process, &limits);
    error
}

pub(super) struct CodecProbe {
    ready: OwnedHandle,
    cap: usize,
}

impl CodecProbe {
    pub(super) fn enter(&self) -> Result<(), Error> {
        // This is called synchronously by FFmpeg while its first frame allocation is in flight.
        if self.cap == 0 {
            // SAFETY: only the test-owned event is signaled. Waiting on our own process
            // holds this callback until the parent terminates and reaps the private job.
            unsafe {
                if SetEvent(self.ready.as_raw_handle()) != 0 {
                    WaitForSingleObject(GetCurrentProcess(), u32::MAX);
                }
            }
            return Err(UNAVAILABLE);
        }

        let page = page_bytes(1)? as usize;
        // SAFETY: reserve private address space owned only by this helper. The cap is
        // larger than one page and page-aligned; we never dereference the reservation.
        unsafe {
            let base = VirtualAlloc(ptr::null(), self.cap, MEM_RESERVE, PAGE_READWRITE);
            if base.is_null() {
                return Err(UNAVAILABLE);
            }
            // The child has already committed private memory. Committing the whole cap
            // must fail, while committing just one page at the same address must work.
            let denied = VirtualAlloc(base, self.cap, MEM_COMMIT, PAGE_READWRITE).is_null();
            let can_commit =
                denied && !VirtualAlloc(base, page, MEM_COMMIT, PAGE_READWRITE).is_null();
            let released = VirtualFree(base, 0, MEM_RELEASE) != 0;
            if can_commit && released && SetEvent(self.ready.as_raw_handle()) != 0 {
                return Err(Error::AllocationFailed);
            }
        }
        Err(UNAVAILABLE)
    }
}

#[test]
#[ignore = "launched by the test-owned capped worker process"]
fn codec_probe_child() {
    let args = std::env::var("ASCII_MEDIA_CODEC_PROBE").unwrap();
    let mut args = args.split_ascii_whitespace();
    let nonce = u128::from_str_radix(args.next().unwrap(), 16).unwrap();
    let parent = args.next().unwrap().parse().unwrap();
    assert!(args.next().is_none());
    let pipe = connect_to_parent(nonce, parent).unwrap();
    // SAFETY: the probe launcher supplies its immutable read-only snapshot and private job.
    let snapshot = unsafe { receive_snapshot(&pipe) }.unwrap();
    let (ready, cap) = receive_probe(&pipe).unwrap();
    let probe = CodecProbe { ready, cap };
    if let Err(error) = run_session(snapshot, &pipe, &pipe, Some(probe)) {
        (&pipe).write_all(&[encode_error(error)]).unwrap();
    }
}
