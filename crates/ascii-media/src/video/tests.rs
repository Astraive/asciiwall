use std::{
    fs::{self, OpenOptions},
    io::{Cursor, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ascii_core::{Budget, BudgetKind, CancellationToken, Error};

use windows_sys::Win32::{
    Foundation::{FILETIME, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{CreateEventW, GetProcessTimes, WaitForSingleObject},
};

use crate::{DecodeLimits, DecodeResources};

use super::{
    RASTER_LIMIT, VideoDecodeLimits, VideoDecoder,
    process::{CodecProbeMode, UNAVAILABLE, Worker, WorkerRuntimeLimits},
};

const WORKER_BYTES: u64 = 32 * 1024 * 1024;
const TIMEOUT_MS: u32 = 10_000;
const ACCESS_SENTINEL_BYTES: &[u8] = b"asciiwall-sec005-private-sentinel";
static NEXT_SENTINEL: AtomicU64 = AtomicU64::new(0);

struct SentinelFile(PathBuf);

impl SentinelFile {
    fn create() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock precedes the Unix epoch")
            .as_nanos();
        for _ in 0..64 {
            let id = NEXT_SENTINEL.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "asciiwall-sec005-{}-{stamp}-{id}.bin",
                std::process::id(),
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    file.write_all(ACCESS_SENTINEL_BYTES).unwrap();
                    return Self(path);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("could not create self-owned sentinel: {error}"),
            }
        }
        panic!("could not allocate a unique self-owned sentinel path");
    }
}

impl Drop for SentinelFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Self-owned stand-in for a file a demuxer would reach through the approved input
/// (a playlist or concat entry). The probe worker derives this exact sibling path.
struct NestedMediaFile(PathBuf);

impl NestedMediaFile {
    fn create_beside(sentinel: &SentinelFile) -> Self {
        let mut path = sentinel.0.as_os_str().to_owned();
        path.push(super::network_probe::NESTED_MEDIA_SUFFIX);
        let path = PathBuf::from(path);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("could not create self-owned nested-media sentinel");
        file.write_all(ACCESS_SENTINEL_BYTES).unwrap();
        Self(path)
    }
}

impl Drop for NestedMediaFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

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
            .as_chunks::<2>()
            .0
            .iter()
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

#[cfg(feature = "worker-boundary-probe")]
fn open_probe(
    limits: &VideoDecodeLimits,
    token: &CancellationToken,
    deny_commit: bool,
) -> (VideoDecoder, OwnedHandle, OwnedHandle) {
    let mode = if deny_commit {
        CodecProbeMode::DenyMemory
    } else {
        CodecProbeMode::StallCodec
    };
    open_probe_with_policy(
        limits,
        token,
        mode,
        WorkerRuntimeLimits::default(),
        &mut None,
        &mut None,
    )
    .unwrap()
}

#[cfg(feature = "worker-boundary-probe")]
fn open_probe_with_policy(
    limits: &VideoDecodeLimits,
    token: &CancellationToken,
    mode: CodecProbeMode,
    runtime_limits: WorkerRuntimeLimits,
    observed_process: &mut Option<OwnedHandle>,
    observed_ready: &mut Option<OwnedHandle>,
) -> Result<(VideoDecoder, OwnedHandle, OwnedHandle), Error> {
    // SAFETY: an unnamed manual-reset event created solely for this test.
    let ready = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    assert!(!ready.is_null());
    let ready = unsafe { OwnedHandle::from_raw_handle(ready) };
    *observed_ready = Some(ready.try_clone().map_err(|_| UNAVAILABLE)?);
    let mut process = None;
    let decoder = VideoDecoder::open_with(
        &mut fixture(),
        limits,
        token,
        |snapshot, cap, cancel, leases| {
            let (worker, handle) = Worker::launch_probe(
                snapshot,
                cap,
                cancel,
                leases,
                &ready,
                mode,
                runtime_limits,
                observed_process,
            )?;
            process = Some(handle);
            Ok(worker)
        },
    )?;
    Ok((decoder, ready, process.ok_or(UNAVAILABLE)?))
}
fn assert_loopback_positive_control(listener: &TcpListener, port: u16) {
    let address = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let client = TcpStream::connect_timeout(&address, Duration::from_millis(500))
        .expect("unrestricted positive-control client could not reach its own listener");
    let deadline = Instant::now() + Duration::from_millis(500);
    let accepted = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("loopback positive control was not accepted: {error}"),
        }
    };
    drop(accepted);
    drop(client);
}

#[test]
#[ignore = "Windows native AppContainer probe; requires the staged worker built with worker-boundary-probe"]
#[cfg(feature = "worker-boundary-probe")]
fn boundary_contract_appcontainer_denies_user_file_loopback_and_child_process() {
    let sentinel = SentinelFile::create();
    let before = fs::read(&sentinel.0).unwrap();
    let nested = NestedMediaFile::create_beside(&sentinel);
    // Positive control: the unrestricted controller can read what the worker must not.
    assert_eq!(fs::read(&nested.0).unwrap(), ACCESS_SENTINEL_BYTES);
    assert!(
        fs::read_dir(sentinel.0.parent().unwrap()).is_ok(),
        "unrestricted controller must be able to enumerate the sentinel directory"
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    assert_loopback_positive_control(&listener, port);
    let token = CancellationToken::new();
    let limits = limits();
    let mut probe_worker = None;
    let mut process = None;
    let mut observed = None;
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let opened = thread::scope(|scope| {
        let watchdog_token = &token;
        scope.spawn(move || {
            if finished_rx
                .recv_timeout(Duration::from_millis(u64::from(TIMEOUT_MS)))
                .is_err()
            {
                watchdog_token.cancel();
            }
        });
        let opened = VideoDecoder::open_with(
            &mut fixture(),
            &limits,
            &token,
            |snapshot, cap, cancel, leases| {
                let (worker, process_handle, denied) =
                    Worker::launch_access_probe(snapshot, cap, cancel, leases, &sentinel.0, port)?;
                probe_worker = Some(worker);
                process = Some(process_handle);
                observed = Some(denied);
                Err(UNAVAILABLE)
            },
        );
        let _ = finished_tx.send(());
        opened
    });
    assert_eq!(
        opened.err(),
        Some(UNAVAILABLE),
        "probe must not open a decoder"
    );
    drop(probe_worker);
    assert_reaped(&process.unwrap(), &limits);
    assert_eq!(fs::read(&sentinel.0).unwrap(), before);
    assert_eq!(fs::read(&nested.0).unwrap(), ACCESS_SENTINEL_BYTES);
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "the worker connected to a controller-owned loopback sentinel"
    );
    let observed = observed.expect("probe reports its denial mask");
    for (bit, (stage, _)) in super::network_probe::PROBES.into_iter().enumerate() {
        assert!(
            u32::from(observed) & (1 << bit) != 0,
            "worker did not observe an explicit OS denial for {stage} (mask {observed:#04x})"
        );
    }
    assert_eq!(
        u32::from(observed),
        super::network_probe::DENIAL_MASK,
        "worker must observe actual access denials for file read/write, loopback, child creation, DNS resolution and nested media I/O"
    );
}

fn wait(handle: &OwnedHandle, milliseconds: u32) -> u32 {
    // SAFETY: the owned event or process stays open for the duration of the wait.
    unsafe { WaitForSingleObject(handle.as_raw_handle(), milliseconds) }
}

fn assert_reaped(process: &OwnedHandle, limits: &VideoDecodeLimits) {
    let deadline = Instant::now() + Duration::from_millis(u64::from(TIMEOUT_MS));
    loop {
        if limits.decode.resources.active_decodes() == 0 {
            assert_eq!(
                wait(process, 0),
                WAIT_OBJECT_0,
                "lease released before the worker exited"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "worker did not release its leases"
        );
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(limits.decode.resources.cpu_bytes_in_use(), 0);
}

#[test]
#[ignore = "requires an AppContainer-readable test binary and staged Windows FFmpeg worker runtime; run explicitly"]
#[cfg(feature = "worker-boundary-probe")]
fn boundary_contract_cancelled_native_codec_reaps_worker() {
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
    assert_reaped(&process, &limits);
    assert_eq!(
        decoder.next_frame(&CancellationToken::new()).err(),
        Some(Error::Cancelled)
    );
}

#[test]
#[ignore = "requires a staged Windows AppContainer worker; exercises startup deadline teardown"]
#[cfg(feature = "worker-boundary-probe")]
fn boundary_contract_startup_deadline_reaps_worker_and_releases_lease() {
    let token = CancellationToken::new();
    let limits = limits();
    let mut process = None;
    let result = open_probe_with_policy(
        &limits,
        &token,
        CodecProbeMode::StallStartup,
        WorkerRuntimeLimits {
            startup: Duration::from_secs(2),
            wall_clock: Duration::from_secs(5),
            cpu: Duration::from_secs(4),
        },
        &mut process,
        &mut None,
    );
    assert!(matches!(
        result,
        Err(Error::BudgetExceeded(BudgetKind::WorkerStartupTime))
    ));
    assert_reaped(process.as_ref().expect("worker was not spawned"), &limits);
}

#[test]
#[ignore = "requires a staged GUI AppContainer worker; exercises the startup deadline after snapshot mapping"]
#[cfg(feature = "worker-boundary-probe")]
fn boundary_contract_startup_deadline_covers_initialization_ack() {
    let token = CancellationToken::new();
    let limits = limits();
    let (mut process, mut ready) = (None, None);
    let result = open_probe_with_policy(
        &limits,
        &token,
        CodecProbeMode::StallInit,
        WorkerRuntimeLimits {
            startup: Duration::from_secs(2),
            wall_clock: Duration::from_secs(10),
            cpu: Duration::from_secs(5),
        },
        &mut process,
        &mut ready,
    );
    assert!(matches!(
        result,
        Err(Error::BudgetExceeded(BudgetKind::WorkerStartupTime))
    ));
    assert_eq!(
        wait(ready.as_ref().expect("missing test event"), 0),
        WAIT_OBJECT_0,
        "worker did not connect, map the snapshot, and enter the pre-ACK stall"
    );
    assert_reaped(process.as_ref().expect("worker was not spawned"), &limits);
}

#[test]
#[ignore = "requires a staged Windows AppContainer worker; exercises wall-clock deadline teardown"]
#[cfg(feature = "worker-boundary-probe")]
fn boundary_contract_wall_clock_deadline_reaps_worker_and_releases_lease() {
    let token = CancellationToken::new();
    let limits = limits();
    let (mut decoder, ready, process) = open_probe_with_policy(
        &limits,
        &token,
        CodecProbeMode::StallCodec,
        WorkerRuntimeLimits {
            startup: Duration::from_secs(5),
            wall_clock: Duration::from_secs(2),
            cpu: Duration::from_secs(5),
        },
        &mut None,
        &mut None,
    )
    .unwrap();
    // No decoder call is active: the timer must terminate an idle worker on its own.
    assert_eq!(wait(&process, TIMEOUT_MS), WAIT_OBJECT_0);
    assert_eq!(
        decoder.next_frame(&token).err(),
        Some(Error::BudgetExceeded(BudgetKind::WorkerWallClockTime))
    );
    assert_eq!(
        wait(&ready, 0),
        WAIT_TIMEOUT,
        "codec was entered before the idle deadline"
    );
    assert_reaped(&process, &limits);
}

#[test]
#[ignore = "requires a staged Windows AppContainer worker; exercises kernel CPU-time limit teardown"]
#[cfg(feature = "worker-boundary-probe")]
fn boundary_contract_cpu_time_limit_reaps_worker_and_releases_lease() {
    let token = CancellationToken::new();
    let limits = limits();
    let (mut decoder, ready, process) = open_probe_with_policy(
        &limits,
        &token,
        CodecProbeMode::BurnCpu,
        WorkerRuntimeLimits {
            startup: Duration::from_secs(5),
            wall_clock: Duration::from_secs(10),
            cpu: Duration::from_secs(1),
        },
        &mut None,
        &mut None,
    )
    .unwrap();
    let error = decoder.next_frame(&token).err();
    assert!(
        matches!(
            error,
            Some(Error::BudgetExceeded(BudgetKind::WorkerCpuTime) | Error::TemporarilyUnavailable)
        ),
        "CPU termination must be reported as a CPU limit only when the job packet is observed: {error:?}"
    );
    assert_eq!(wait(&ready, 0), WAIT_OBJECT_0, "CPU loop was not entered");
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: the retained process handle and all four output slots remain valid.
    assert_ne!(
        unsafe {
            GetProcessTimes(
                process.as_raw_handle(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        },
        0
    );
    let user_ticks = (u64::from(user.dwHighDateTime) << 32) | u64::from(user.dwLowDateTime);
    assert!(
        user_ticks >= 10_000_000,
        "worker exited before consuming the configured user CPU time"
    );
    assert_reaped(&process, &limits);
}

#[test]
#[ignore = "requires an AppContainer-readable test binary and staged Windows FFmpeg worker runtime; run explicitly"]
#[cfg(feature = "worker-boundary-probe")]
fn boundary_contract_private_job_commit_denial_reaps_worker() {
    let result = private_job_commit_denial();
    eprintln!("Private job commit denial reported as {result:?}");
}

#[test]
#[ignore = "hard-limit completion packets are best-effort; run for positive Windows host evidence"]
#[cfg(feature = "worker-boundary-probe")]
fn observe_private_job_limit_packet() {
    assert_eq!(
        private_job_commit_denial(),
        RASTER_LIMIT,
        "Windows did not report an observable private job limit event"
    );
}

#[cfg(feature = "worker-boundary-probe")]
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
