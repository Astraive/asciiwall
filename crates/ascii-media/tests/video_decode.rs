#![cfg(all(
    feature = "video-ffmpeg",
    target_arch = "x86_64",
    target_os = "windows",
    target_env = "msvc"
))]

use std::{
    fs::{File, OpenOptions},
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ascii_core::{
    Budget, BudgetKind, CancellationToken, Error, MalformedReason, RasterOrientation,
    UnsupportedReason,
};
use ascii_media::{
    DecodeLimits, DecodeResources,
    video::{VideoCodec, VideoDecodeLimits, VideoDecoder, VideoTimeBase},
};
use sha2::{Digest, Sha256};

// This is a compile-time requirement on the public API, not a native runtime test.
const _: fn() = {
    fn assert_send<T: Send>() {}
    assert_send::<VideoDecoder>
};

// Repository-authored, synthetic 18×10 monochrome solids (0, 128, 255); no third-party media.
// VP8: Pillow 12.2.0/libwebp 1.6.0, Image.new("RGB", (18,10), (tone,)*3),
// save(format="WEBP",lossless=False,quality=80,method=6,exact=True), take VP8 RIFF chunk.
// VP9: Chromium 158.0.8127.108 WebCodecs software, 18×10 RGBA grayscale/alpha=255,
// each independently forced keyframe; input microseconds 0/33333/66666; config
// vp09.00.10.08, 100000 bit/s, 30 fps, latencyMode=realtime, prefer-software.
// Both: version 0 IVF, width/height=18/10, rate/scale=30000/1001, declared packets=3,
// unused field=0, explicit ticks 3/7/17. Only the fixture generation uses external codecs.
const VP8: [&str; 3] = [
    "b002009d012a12000a003e6d2c9145a422a19804004006c4b480003d900000fefb9cc000",
    "b002009d012a12000a003e6d2c9345a422a19804004006c4b480004ac40000e44000",
    "b002009d012a12000a003e6d2c9145a422a19804004006c4b480003d900000fefb218000",
];
const VP9: [&str; 3] = [
    "8249834250011000960638241c183a0000204000315fffffb74603e63aa44484fbf2f56c2e91a2ecd3d7c926756762cf396b50f1ecbc09a61c596b00",
    "8249834250011000960438241c182600002040000f00",
    "8249834250011000960438241c181c0000204000358fffffab7a6ffe37d2bb5b948b3f6582f2b957e254a504e457c43a06287c3a79e364bec989a4016b1e861bdfc000",
];
const VP8_HASH: &str = "c7d01553d72b3ca60979bac146aef1c0d9d6ff8e7cca86dbb6082292d068a30e";
const VP9_HASH: &str = "3780699cff1125151f9b7137a6dafd23a59e39ea13825541da463e0ddcf7242f";
const SETTINGS: &str = concat!(
    "vp8:Pillow=12.2.0 libwebp=1.6.0 RGB=18x10 tones=0,128,255 quality=80 method=6 exact=true lossless=false;",
    "vp9:Chromium=158.0.8127.108 vp09.00.10.08 RGBA=18x10 tones=0,128,255 alpha=255 bitrate=100000 ",
    "framerate=30 realtime prefer-software keyframes=true us=0,33333,66666;ivf:version=0 rate=30000 scale=1001 pts=3,7,17",
);
const RASTER_LIMIT: Error = Error::BudgetExceeded(BudgetKind::RasterBytes);
const INVALID: Error = Error::Malformed(MalformedReason::InvalidEncodedData);
const WORKER_BYTES: u64 = 32 * 1024 * 1024;
const SESSION_BYTES: u64 = WORKER_BYTES + 6 * 4096;
const RGB_BYTES: usize = 18 * 10 * 3;

fn fixture(codec: VideoCodec) -> Vec<u8> {
    let (tag, packets) = match codec {
        VideoCodec::Vp8 => (b"VP80", VP8),
        VideoCodec::Vp9 => (b"VP90", VP9),
    };
    let mut bytes = Vec::from(b"DKIF\0\0\x20\0".as_slice());
    bytes.extend_from_slice(tag);
    bytes.extend_from_slice(&18u16.to_le_bytes());
    bytes.extend_from_slice(&10u16.to_le_bytes());
    bytes.extend_from_slice(&30000u32.to_le_bytes());
    bytes.extend_from_slice(&1001u32.to_le_bytes());
    bytes.extend_from_slice(&3u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    for (pts, encoded) in [3u64, 7, 17].into_iter().zip(packets) {
        bytes.extend_from_slice(&((encoded.len() / 2) as u32).to_le_bytes());
        bytes.extend_from_slice(&pts.to_le_bytes());
        bytes.extend(
            encoded
                .as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|hex| u8::from_str_radix(std::str::from_utf8(hex).unwrap(), 16).unwrap()),
        );
    }
    bytes
}

fn limits(bytes: u64) -> VideoDecodeLimits {
    VideoDecodeLimits {
        decode: DecodeLimits::new(
            Budget::new(0, WORKER_BYTES * 2, 100_000),
            DecodeResources::new(1, bytes),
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

fn open(
    bytes: Vec<u8>,
    limits: &VideoDecodeLimits,
    cancel: &CancellationToken,
) -> Result<VideoDecoder, Error> {
    VideoDecoder::open(&mut Cursor::new(bytes), limits, cancel)
}

fn wait_for_lease_release(resources: &DecodeResources, expected_bytes: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if resources.active_decodes() == 0 && resources.cpu_bytes_in_use() == expected_bytes {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn io_policy_approved_file_rejects_urls_and_manifests() {
    let cancel = CancellationToken::new();
    let limits = limits(WORKER_BYTES * 2);
    let denied = [
        b"HTTPS://example.invalid/a.ivf".as_slice(),
        b"file:///C:/fixture.ivf",
        b"concat:../target",
        b"#EXTM3U\n../sibling.ivf",
        b"ffconcat version 1.0\nfile ../sibling.ivf",
        b"\xef\xbb\xbf [playlist]\nFile1=other.ivf",
        b"<MPD><BaseURL>http://test.invalid",
        b"../sibling.ivf",
    ];
    for bytes in denied {
        assert_eq!(
            open(bytes.to_vec(), &limits, &cancel).err(),
            Some(Error::PermissionDenied)
        );
        assert_eq!(limits.decode.resources.cpu_bytes_in_use(), 0);
        assert_eq!(limits.decode.resources.active_decodes(), 0);
    }
    let mov = b"\0\0\0\x18ftypisom\0\0\0\0isom";
    assert_eq!(
        open(mov.to_vec(), &limits, &cancel).err(),
        Some(Error::Unsupported(UnsupportedReason::UnsupportedFormat))
    );

    let path = TempFile(std::env::temp_dir().join(format!(
            "asciiwall-vid001-{}-{}.ivf",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
    let mut writer = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path.0)
        .unwrap();
    writer.write_all(b"prior bytes!").unwrap();
    writer.write_all(&fixture(VideoCodec::Vp8)).unwrap();
    drop(writer);
    let mut file = File::open(&path.0).unwrap();
    file.seek(SeekFrom::Start(12)).unwrap();
    let mut decoder = VideoDecoder::open(&mut file, &limits, &cancel).unwrap();
    drop(file);
    assert_eq!(
        decoder
            .next_frame(&cancel)
            .unwrap()
            .unwrap()
            .video_metadata()
            .unwrap()
            .pts,
        Some(3)
    );
}

struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// This must run with a separately staged `video-ffmpeg`-only worker, not a probe or
// diagnostics build. The staging recipe records the exact worker artifact used.
#[cfg(not(feature = "worker-diagnostics"))]
#[test]
fn boundary_contract_production_feature_worker_initializes_and_decodes() {
    let token = CancellationToken::new();
    let limits = limits(WORKER_BYTES * 2);
    for codec in [VideoCodec::Vp8, VideoCodec::Vp9] {
        let mut decoder = open(fixture(codec), &limits, &token)
            .expect("production-feature worker failed to complete initialization");
        let frame = decoder
            .next_frame(&token)
            .expect("production-feature worker failed to decode")
            .expect("synthetic fixture did not produce a frame");
        assert_eq!(frame.pixels().len(), RGB_BYTES);
        drop(frame);
        drop(decoder);
        assert!(wait_for_lease_release(&limits.decode.resources, 0));
    }
}
#[cfg(not(feature = "worker-diagnostics"))]
#[test]
fn boundary_contract_production_feature_concurrent_worker_launches() {
    const WORKERS: usize = 4;
    let resources = DecodeResources::new(WORKERS as u32, WORKERS as u64 * WORKER_BYTES * 2);
    std::thread::scope(|scope| {
        let (prepared_tx, prepared_rx) = mpsc::sync_channel(WORKERS);
        let (opened_tx, opened_rx) = mpsc::sync_channel(WORKERS);
        let mut starts = Vec::new();
        let mut releases = Vec::new();
        let workers: Vec<_> = (0..WORKERS)
            .map(|_| {
                let resources = resources.clone();
                let opened_tx = opened_tx.clone();
                let prepared_tx = prepared_tx.clone();
                let (start_tx, start_rx) = mpsc::sync_channel(1);
                starts.push(start_tx);
                let (release_tx, release_rx) = mpsc::sync_channel(1);
                releases.push(release_tx);
                scope.spawn(move || -> Result<(), String> {
                    let token = CancellationToken::new();
                    let mut limits = limits(WORKER_BYTES * 2);
                    limits.decode.resources = resources;
                    let input = fixture(VideoCodec::Vp8);
                    prepared_tx
                        .send(())
                        .map_err(|_| "start observer disconnected".to_owned())?;
                    drop(prepared_tx);
                    match start_rx.recv_timeout(Duration::from_secs(20)) {
                        Ok(true) => {}
                        _ => return Err("worker start rendezvous failed".to_owned()),
                    }
                    let mut decoder = match open(input, &limits, &token) {
                        Ok(decoder) => decoder,
                        Err(error) => {
                            let _ = opened_tx.send(Err(error));
                            return Err(format!("concurrent worker open failed: {error:?}"));
                        }
                    };
                    opened_tx
                        .send(Ok(()))
                        .map_err(|_| "open observer disconnected".to_owned())?;
                    match release_rx.recv_timeout(Duration::from_secs(45)) {
                        Ok(true) => {}
                        _ => {
                            return Err(
                                "worker released without a successful overlap check".to_owned()
                            );
                        }
                    }
                    let frame = decoder
                        .next_frame(&token)
                        .map_err(|error| format!("concurrent decode failed: {error:?}"))?
                        .ok_or("synthetic fixture did not produce a frame")?;
                    if frame.pixels().len() != RGB_BYTES {
                        return Err("decoded frame had an unexpected size".to_owned());
                    }
                    Ok(())
                })
            })
            .collect();
        drop(opened_tx);
        drop(prepared_tx);

        // All workers must be ready before any may open. A missing or panicked worker
        // cannot strand the others indefinitely at a barrier.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut failure = None;
        for _ in 0..WORKERS {
            if let Err(error) = prepared_rx
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            {
                failure = Some(format!("worker start rendezvous failed: {error}"));
                break;
            }
        }
        for start in starts {
            let _ = start.send(failure.is_none());
        }

        // Each success keeps its decoder alive until released. Do not panic while workers
        // are waiting: a failed open, disconnection, or deadline releases every waiter.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        if failure.is_none() {
            for _ in 0..WORKERS {
                match opened_rx
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        failure = Some(format!("concurrent open failed: {error:?}"));
                        break;
                    }
                    Err(error) => {
                        failure = Some(format!("timed out waiting for all worker opens: {error}"));
                        break;
                    }
                }
            }
        }
        if failure.is_none()
            && (resources.active_decodes() != WORKERS as u32
                || resources.cpu_bytes_in_use() != WORKERS as u64 * SESSION_BYTES)
        {
            failure = Some("all worker owners were not simultaneously live".to_owned());
        }
        for release in releases {
            let _ = release.send(failure.is_none());
        }
        for worker in workers {
            match worker.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) if failure.is_none() => failure = Some(error),
                Err(_) if failure.is_none() => {
                    failure = Some("concurrent worker panicked".to_owned())
                }
                _ => {}
            }
        }
        if failure.is_none() && !wait_for_lease_release(&resources, 0) {
            failure = Some("worker resource leases were not released".to_owned());
        }
        if let Some(error) = failure {
            panic!("{error}");
        }
    });
}

#[test]
fn boundary_contract_decodes_owned_strided_vp8_and_vp9_frames() {
    let settings_hash = format!("{:x}", Sha256::digest(SETTINGS));
    assert_eq!(
        settings_hash,
        "d4da2bbba92c8abfded4df2cafad72cd5ac43d6dadbb94ca6b67861570a2eddd"
    );
    eprintln!("Video fixture encoder settings SHA-256 {settings_hash}");
    let cancel = CancellationToken::new();
    let limits = limits(WORKER_BYTES * 2);
    for (codec, hash) in [(VideoCodec::Vp8, VP8_HASH), (VideoCodec::Vp9, VP9_HASH)] {
        let bytes = fixture(codec);
        let fixture_hash = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(fixture_hash, hash);
        eprintln!("{codec:?} IVF SHA-256 {fixture_hash}");
        let mut decoder = open(bytes, &limits, &cancel).unwrap();
        let stream = decoder.metadata();
        assert_eq!(stream.codec, codec);
        assert_eq!(
            stream.time_base,
            VideoTimeBase {
                numerator: 1001,
                denominator: 30000
            }
        );
        assert_eq!(stream.first_packet_pts, 3);
        assert_eq!(stream.packet_count, 3);
        assert_eq!(stream.orientation, RasterOrientation::TopDown);
        let first = decoder.next_frame(&cancel).unwrap().unwrap();
        assert_eq!(first.row_stride(), 54);
        assert_eq!(first.pixels().len(), RGB_BYTES);
        assert_eq!(first.video_metadata().unwrap().pts, Some(3));
        assert_eq!(first.video_metadata().unwrap().duration, None);
        assert_eq!(
            first.video_metadata().unwrap().source_orientation,
            RasterOrientation::TopDown
        );
        assert_eq!(first.video_metadata().unwrap().time_base, stream.time_base);
        let source = first.video_metadata().unwrap().source_color;
        use ascii_media::video::{VideoColorMatrix, VideoColorRange};
        assert_eq!(
            (source.matrix, source.range),
            match codec {
                VideoCodec::Vp8 => (VideoColorMatrix::Bt470Bg, VideoColorRange::Limited),
                VideoCodec::Vp9 => (VideoColorMatrix::Bt709, VideoColorRange::Full),
            }
        );
        assert!(first.pixels().iter().all(|&byte| byte <= 4));
        for (pts, value) in [(7, 128u8), (17, 255u8)] {
            let frame = decoder.next_frame(&cancel).unwrap().unwrap();
            assert_eq!(frame.video_metadata().unwrap().pts, Some(pts));
            assert!(frame.pixels().iter().all(|&byte| byte.abs_diff(value) <= 4));
        }
        assert!(decoder.next_frame(&cancel).unwrap().is_none());
        assert!(decoder.next_frame(&cancel).unwrap().is_none());
        drop(decoder);
        assert_eq!(first.pixels().len(), RGB_BYTES);
        assert!(wait_for_lease_release(
            &limits.decode.resources,
            RGB_BYTES as u64
        ));
        drop(first);
        assert_eq!(limits.decode.resources.cpu_bytes_in_use(), 0);
    }
}

#[test]
fn boundary_contract_drains_seeks_resets_and_charges_preroll() {
    let token = CancellationToken::new();
    let limits = limits(WORKER_BYTES * 2);
    let mut decoder = open(fixture(VideoCodec::Vp9), &limits, &token).unwrap();
    assert!(decoder.drain(&token).unwrap().is_none());
    assert!(decoder.next_frame(&token).unwrap().is_none());
    decoder.seek(8, &token).unwrap();
    assert_eq!(
        decoder
            .next_frame(&token)
            .unwrap()
            .unwrap()
            .video_metadata()
            .unwrap()
            .pts,
        Some(17)
    );
    assert!(decoder.drain(&token).unwrap().is_none());
    decoder.reset(&token).unwrap();
    assert_eq!(
        decoder
            .next_frame(&token)
            .unwrap()
            .unwrap()
            .video_metadata()
            .unwrap()
            .pts,
        Some(3)
    );
    decoder.seek(18, &token).unwrap();
    assert!(decoder.next_frame(&token).unwrap().is_none());
    drop(decoder);
    assert!(wait_for_lease_release(&limits.decode.resources, 0));

    let limited = VideoDecodeLimits {
        max_packets: 3,
        ..limits
    };
    let mut decoder = open(fixture(VideoCodec::Vp8), &limited, &token).unwrap();
    assert!(decoder.next_frame(&token).unwrap().is_some());
    decoder.seek(17, &token).unwrap();
    assert_eq!(
        decoder.next_frame(&token).err(),
        Some(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    assert!(wait_for_lease_release(&limited.decode.resources, 0));
}

#[test]
fn boundary_contract_shared_admission_and_release() {
    let token = CancellationToken::new();
    let mut admitted = limits(SESSION_BYTES + RGB_BYTES as u64);
    let mut decoder = open(fixture(VideoCodec::Vp8), &admitted, &token).unwrap();
    assert_eq!(admitted.decode.resources.cpu_bytes_in_use(), SESSION_BYTES);
    assert_eq!(
        open(fixture(VideoCodec::Vp8), &admitted, &token).err(),
        Some(Error::BudgetExceeded(BudgetKind::DecodeConcurrency))
    );
    let frame = decoder.next_frame(&token).unwrap().unwrap();
    assert_eq!(
        admitted.decode.resources.cpu_bytes_in_use(),
        SESSION_BYTES + RGB_BYTES as u64
    );
    assert_eq!(decoder.next_frame(&token).err(), Some(RASTER_LIMIT));
    assert!(wait_for_lease_release(
        &admitted.decode.resources,
        RGB_BYTES as u64
    ));
    drop(frame);
    assert_eq!(admitted.decode.resources.cpu_bytes_in_use(), 0);
    assert!(open(fixture(VideoCodec::Vp8), &admitted, &token).is_ok());
    assert!(wait_for_lease_release(&admitted.decode.resources, 0));
    admitted.decode.max_decoder_bytes = 4096;
    assert_eq!(
        open(fixture(VideoCodec::Vp8), &admitted, &token).err(),
        Some(RASTER_LIMIT)
    );
    admitted.decode.max_decoder_bytes = WORKER_BYTES;
    admitted.decode.max_width = 17;
    assert_eq!(
        open(fixture(VideoCodec::Vp8), &admitted, &token).err(),
        Some(RASTER_LIMIT)
    );
    assert_eq!(admitted.decode.resources.active_decodes(), 0);
    assert_eq!(admitted.decode.resources.cpu_bytes_in_use(), 0);
}

#[test]
fn boundary_contract_reports_malformed_and_unsupported_without_frames() {
    let token = CancellationToken::new();
    let limits = limits(WORKER_BYTES * 2);
    let mut truncated = fixture(VideoCodec::Vp8);
    truncated.pop();
    assert_eq!(open(truncated, &limits, &token).err(), Some(INVALID));
    let mut unsupported = fixture(VideoCodec::Vp8);
    unsupported[8..12].copy_from_slice(b"AV01");
    assert_eq!(
        open(unsupported, &limits, &token).err(),
        Some(Error::Unsupported(UnsupportedReason::UnsupportedFormat))
    );
    let mut bad = fixture(VideoCodec::Vp8);
    bad[44..80].fill(0);
    let mut decoder = open(bad, &limits, &token).unwrap();
    assert_eq!(decoder.next_frame(&token).err(), Some(INVALID));
    assert!(wait_for_lease_release(&limits.decode.resources, 0));
    assert!(open(fixture(VideoCodec::Vp8), &limits, &token).is_ok());
}

#[test]
fn boundary_contract_cancelled_ingestion_releases_the_job() {
    let token = CancellationToken::new();
    let limits = limits(WORKER_BYTES * 2);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    thread::scope(|scope| {
        let cancel = &token;
        let limits = &limits;
        scope.spawn(move || {
            let mut source = BlockedRead {
                inner: Cursor::new(fixture(VideoCodec::Vp8)),
                gate: Some((entered_tx, release_rx)),
            };
            let result = VideoDecoder::open(&mut source, limits, cancel).err();
            finished_tx.send(result).unwrap();
        });
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        token.cancel();
        assert_eq!(finished_rx.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(limits.decode.resources.active_decodes(), 1);
        assert_eq!(limits.decode.resources.cpu_bytes_in_use(), 4096);
        release_tx.send(()).unwrap();
        assert_eq!(
            finished_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
            Some(Error::Cancelled)
        );
    });
    assert_eq!(limits.decode.resources.cpu_bytes_in_use(), 0);
    assert_eq!(limits.decode.resources.active_decodes(), 0);
    let fresh = CancellationToken::new();
    let mut decoder = open(fixture(VideoCodec::Vp8), &limits, &fresh).unwrap();
    assert_eq!(decoder.next_frame(&token).err(), Some(Error::Cancelled));
    assert!(wait_for_lease_release(&limits.decode.resources, 0));
}

struct BlockedRead {
    inner: Cursor<Vec<u8>>,
    gate: Option<(Sender<()>, Receiver<()>)>,
}

impl Read for BlockedRead {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.inner.position() >= 32
            && let Some((entered, release)) = self.gate.take()
        {
            entered.send(()).unwrap();
            release
                .recv_timeout(Duration::from_secs(10))
                .map_err(|error| io::Error::new(io::ErrorKind::TimedOut, error))?;
        }
        self.inner.read(bytes)
    }
}
impl Seek for BlockedRead {
    fn seek(&mut self, seek: SeekFrom) -> io::Result<u64> {
        self.inner.seek(seek)
    }
}

#[test]
fn io_policy_rejects_a_handle_that_cannot_seek_to_its_approved_offset() {
    struct BadSeek(Cursor<Vec<u8>>);
    impl Read for BadSeek {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.0.read(bytes)
        }
    }
    impl Seek for BadSeek {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            if matches!(from, SeekFrom::Start(0)) {
                return Ok(1);
            }
            self.0.seek(from)
        }
    }
    let limits = limits(WORKER_BYTES * 2);
    let mut handle = BadSeek(Cursor::new(fixture(VideoCodec::Vp8)));
    assert_eq!(
        VideoDecoder::open(&mut handle, &limits, &CancellationToken::new()).err(),
        Some(INVALID)
    );
    assert_eq!(limits.decode.resources.cpu_bytes_in_use(), 0);
    assert_eq!(limits.decode.resources.active_decodes(), 0);
}
