use std::{
    fs::{self, OpenOptions},
    io::{Cursor, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::Command,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ascii_core::{Budget, CancellationToken, Error};

use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        },
        Threading::{CreateEventW, GetCurrentProcess, SetEvent, WaitForSingleObject},
    },
};

use crate::{DecodeLimits, DecodeResources};

use super::{
    RASTER_LIMIT, VideoDecodeLimits, VideoDecoder,
    native::encode_error,
    process::{
        UNAVAILABLE, Worker, connect_to_parent, page_bytes, receive_probe, receive_snapshot,
    },
    worker::run_session,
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

fn open_probe(
    limits: &VideoDecodeLimits,
    token: &CancellationToken,
    deny_commit: bool,
) -> (VideoDecoder, OwnedHandle, OwnedHandle) {
    open_probe_mode(limits, token, deny_commit, None)
}

fn open_probe_mode(
    limits: &VideoDecodeLimits,
    token: &CancellationToken,
    deny_commit: bool,
    access_probe: Option<(&Path, u16)>,
) -> (VideoDecoder, OwnedHandle, OwnedHandle) {
    // SAFETY: an unnamed manual-reset event created solely for this test.
    let ready = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    assert!(!ready.is_null());
    let ready = unsafe { OwnedHandle::from_raw_handle(ready) };
    let mut process = None;
    let decoder =
        VideoDecoder::open_with(&mut fixture(), limits, token, |snapshot, cap, cancel| {
            let (worker, handle) =
                Worker::launch_probe(snapshot, cap, cancel, &ready, deny_commit, access_probe)?;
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
#[ignore = "requires an AppContainer-readable test binary and staged Windows FFmpeg worker runtime; run explicitly"]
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
#[ignore = "requires an AppContainer-readable test binary and staged Windows FFmpeg worker runtime; run explicitly"]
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

#[test]
#[ignore = "Windows native AppContainer probe; requires an AppContainer-readable test binary and FFmpeg runtime"]
fn boundary_contract_appcontainer_denies_user_file_loopback_and_child_process() {
    let sentinel = SentinelFile::create();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let token = CancellationToken::new();
    let limits = limits();
    let (mut decoder, ready, process) =
        open_probe_mode(&limits, &token, false, Some((&sentinel.0, port)));

    let result = decoder.next_frame(&token).err();
    assert_eq!(
        wait(&ready, 0),
        WAIT_OBJECT_0,
        "worker did not complete each denial attempt"
    );
    assert_eq!(
        result,
        Some(Error::PermissionDenied),
        "the AppContainer must deny reading and writing a user sentinel, loopback access, and child creation"
    );
    drop(decoder);
    assert_reaped(&process, &limits);
    assert_eq!(fs::read(&sentinel.0).unwrap(), ACCESS_SENTINEL_BYTES);
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "the worker connected to a controller-owned loopback sentinel"
    );
}

pub(super) struct CodecProbe {
    ready: OwnedHandle,
    cap: usize,
    access: Option<AccessProbe>,
}

struct AccessProbe {
    path: PathBuf,
    port: u16,
}

impl CodecProbe {
    pub(super) fn enter(&self) -> Result<(), Error> {
        if let Some(access) = &self.access {
            let read_denied = file_read_is_denied(&access.path);
            let write_denied = file_write_is_denied(&access.path);
            let network_denied = loopback_is_denied(access.port);
            let child_denied = child_process_is_denied();
            let denied = read_denied && write_denied && network_denied && child_denied;
            // SAFETY: this event was duplicated only from this test's own parent.
            if unsafe { SetEvent(self.ready.as_raw_handle()) } == 0 {
                return Err(UNAVAILABLE);
            }
            return Err(if denied {
                Error::PermissionDenied
            } else {
                UNAVAILABLE
            });
        }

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

fn file_read_is_denied(path: &Path) -> bool {
    match std::fs::File::open(path) {
        Err(error) => error.kind() == std::io::ErrorKind::PermissionDenied,
        Ok(mut file) => {
            let mut byte = [0];
            matches!(
                file.read_exact(&mut byte),
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied
            )
        }
    }
}

fn file_write_is_denied(path: &Path) -> bool {
    match OpenOptions::new().write(true).open(path) {
        Err(error) => error.kind() == std::io::ErrorKind::PermissionDenied,
        Ok(mut file) => {
            matches!(
                file.write_all(b"x"),
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied
            )
        }
    }
}

fn loopback_is_denied(port: u16) -> bool {
    let address = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    matches!(
        TcpStream::connect_timeout(&address, Duration::from_millis(500)),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied
    )
}

fn child_process_is_denied() -> bool {
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    match Command::new(executable)
        .args([
            "--ignored",
            "--exact",
            "video::tests::nested_process_sentinel_child",
        ])
        .spawn()
    {
        Err(error) => error.kind() == std::io::ErrorKind::PermissionDenied,
        Ok(mut child) => {
            // Only our own test sentinel can be created. Always terminate/reap it here if
            // the policy unexpectedly permits process creation.
            let _ = child.kill();
            let _ = child.wait();
            false
        }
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
    let access = if cap == usize::MAX {
        const MAX_PATH_UNITS: usize = (4096 - 16 - 6) / 2;
        let mut header = [0; 6];
        (&pipe).read_exact(&mut header).unwrap();
        let port = u16::from_le_bytes(header[..2].try_into().unwrap());
        let units = u32::from_le_bytes(header[2..].try_into().unwrap()) as usize;
        assert!(port != 0 && units != 0 && units <= MAX_PATH_UNITS);
        let mut bytes = vec![0; units * 2];
        (&pipe).read_exact(&mut bytes).unwrap();
        let wide: Vec<_> = bytes
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .collect();
        let path = PathBuf::from(std::ffi::OsString::from_wide(&wide));
        assert!(path.is_absolute());
        Some(AccessProbe { path, port })
    } else {
        None
    };
    let probe = CodecProbe { ready, cap, access };
    if let Err(error) = run_session(snapshot, &pipe, &pipe, Some(probe)) {
        (&pipe).write_all(&[encode_error(error)]).unwrap();
    }
}

#[test]
#[ignore = "only started by the AppContainer child-process denial probe"]
fn nested_process_sentinel_child() {}
