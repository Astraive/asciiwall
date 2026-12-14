#[cfg(feature = "worker-boundary-probe")]
use super::process::{page_bytes, receive_probe};
use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_int, c_void},
    io::{Read, Write},
    ptr, slice,
};
#[cfg(feature = "worker-boundary-probe")]
use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    os::windows::io::{AsRawHandle, OwnedHandle},
    process::Command,
    time::Duration,
};
#[cfg(feature = "worker-boundary-probe")]
use windows_sys::Win32::Networking::WinSock::{
    ADDRINFOW, AF_INET, FD_SET, FIONBIO, FreeAddrInfoW, GetAddrInfoW, IN_ADDR, IN_ADDR_0,
    INVALID_SOCKET, IPPROTO_TCP, SO_ERROR, SOCK_STREAM, SOCKADDR_IN, SOL_SOCKET, TIMEVAL,
    WSACleanup, WSADATA, WSAEACCES, WSAEALREADY, WSAECONNREFUSED, WSAEINPROGRESS, WSAETIMEDOUT,
    WSAEWOULDBLOCK, WSAGetLastError, WSAHOST_NOT_FOUND, WSANO_DATA, WSANO_RECOVERY, WSAStartup,
    WSATRY_AGAIN, closesocket, connect, getsockopt, ioctlsocket, select, socket,
};
#[cfg(feature = "worker-boundary-probe")]
use windows_sys::Win32::System::{
    Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree},
    Threading::{GetCurrentProcess, SetEvent, WaitForSingleObject},
};

use ascii_core::{ColorPrimaries, Error, TransferFunction, UnsupportedReason};
use av::{
    AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic,
    AVPixelFormat,
};
use ffmpeg_sys_next as av;

use super::{
    INVALID_DATA, RASTER_LIMIT, VideoCodec, VideoColorMatrix, VideoColorRange, VideoFrameMetadata,
    VideoSourceColor, VideoStreamMetadata,
    channel::{BOOTSTRAP_BYTES, CANDIDATES, Channel, Locations},
    input::{FILE_HEADER, Record, header_metadata, pixel_count, record},
    native::{COPY, END_INPUT, INIT_LEN, RECEIVE, REWIND, SEND, encode_error, encode_metadata},
    process::{
        Snapshot, UNAVAILABLE, WORKER_EXIT_ARGUMENTS, WORKER_EXIT_CHANNEL, WORKER_EXIT_SESSION,
        WORKER_EXIT_SNAPSHOT, receive_snapshot, validate_worker_job,
    },
};

const NO_DATA: c_int = av::AVERROR(libc::EAGAIN);
const BAD_DATA: c_int = av::AVERROR_INVALIDDATA;
const DENIED: c_int = av::AVERROR(libc::EACCES);
const IO_BYTES: c_int = 4096;
const UNSUPPORTED: Error = Error::Unsupported(UnsupportedReason::UnsupportedFormat);
const PIXEL_FORMAT: Error = Error::Unsupported(UnsupportedReason::PixelFormat);
const COLOR: Error = Error::Unsupported(UnsupportedReason::ColorDescription);

/// Private process protocol entry point, used only by the packaged companion executable.
///
/// # Safety
/// The worker must be invoked by the trusted packaged launcher, which supplies the
/// private connection and duplicates its published, immutable section into this process.
#[doc(hidden)]
pub unsafe fn run_worker() -> i32 {
    #[cfg(feature = "worker-boundary-probe")]
    if is_probe_sentinel() {
        std::thread::sleep(Duration::from_secs(3));
        return 0;
    }
    let Some((challenge, locations, mode)) = launch_args() else {
        return startup_failure(WORKER_EXIT_ARGUMENTS);
    };
    #[cfg(not(feature = "worker-boundary-probe"))]
    let _ = mode;
    #[cfg(feature = "worker-boundary-probe")]
    if mode == LaunchMode::EarlyExit {
        return 0;
    }
    #[cfg(feature = "worker-boundary-probe")]
    if mode == LaunchMode::StallConnect {
        // Only this test-owned worker is blocked; the parent's startup timer terminates it.
        unsafe { WaitForSingleObject(GetCurrentProcess(), 60_000) };
        return startup_failure(WORKER_EXIT_SESSION);
    }
    let Ok(Channel { mut rx, mut tx }) = Channel::child(&locations, challenge) else {
        return startup_failure(WORKER_EXIT_CHANNEL);
    };
    if validate_worker_job().is_err() {
        return startup_failure(WORKER_EXIT_CHANNEL);
    }
    if tx.write_all(&challenge.to_le_bytes()).is_err() {
        return startup_failure(WORKER_EXIT_CHANNEL);
    }
    // SAFETY: the caller is the trusted launcher. The private channel's handles were
    // installed by that launcher before the worker ran; there is no public accept endpoint.
    let snapshot = match unsafe { receive_snapshot(&mut rx) } {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let _ = tx.write_all(&[encode_error(error)]);
            return startup_failure(WORKER_EXIT_SNAPSHOT);
        }
    };
    #[cfg(feature = "worker-boundary-probe")]
    if mode == LaunchMode::BoundaryProbe {
        let result = run_boundary_access_probe(&mut rx);
        match result {
            Ok((result, connect_incomplete)) => {
                if tx.write_all(&result).is_ok() {
                    // The base response is already published before optional OS diagnosis.
                    // Its socket status and denial bits are never modified by the diagnosis.
                    let records = super::network_probe::observe(connect_incomplete);
                    let _ = tx.write_all(&records);
                }
                return 0;
            }
            Err(error) => {
                let _ = tx.write_all(&[encode_error(error)]);
                return startup_failure(WORKER_EXIT_SESSION);
            }
        }
    }
    #[cfg(feature = "worker-boundary-probe")]
    let probe = if matches!(mode, LaunchMode::LifecycleProbe | LaunchMode::StallInit) {
        let (ready, cap) = match receive_probe(&mut rx) {
            Ok(value) => value,
            Err(_) => return startup_failure(WORKER_EXIT_SESSION),
        };
        if mode == LaunchMode::StallInit {
            // Prove the worker mapped its snapshot and reached the pre-INIT stall.
            unsafe {
                if SetEvent(ready.as_raw_handle()) != 0 {
                    WaitForSingleObject(GetCurrentProcess(), 60_000);
                }
            }
            return startup_failure(WORKER_EXIT_SESSION);
        }
        Some(CodecProbe { ready, cap })
    } else {
        None
    };
    if let Err(error) = run_session(
        snapshot,
        &mut rx,
        &mut tx,
        #[cfg(feature = "worker-boundary-probe")]
        probe,
    ) {
        let _ = tx.write_all(&[encode_error(error)]);
        return startup_failure(WORKER_EXIT_SESSION);
    }
    0
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchMode {
    Decoder,
    #[cfg(feature = "worker-boundary-probe")]
    BoundaryProbe,
    #[cfg(feature = "worker-boundary-probe")]
    LifecycleProbe,
    #[cfg(feature = "worker-boundary-probe")]
    StallConnect,
    #[cfg(feature = "worker-boundary-probe")]
    StallInit,
    #[cfg(feature = "worker-boundary-probe")]
    EarlyExit,
}

fn launch_args() -> Option<(u128, Locations, LaunchMode)> {
    let mut args = std::env::args_os().skip(1);
    let challenge = u128::from_str_radix(args.next()?.to_str()?, 16).ok()?;
    if args.next()?.to_str()?.parse::<usize>().ok()? != BOOTSTRAP_BYTES {
        return None;
    }
    let mut locations = [0; CANDIDATES];
    for address in &mut locations {
        *address = usize::from_str_radix(args.next()?.to_str()?, 16).ok()?;
        if *address == 0 {
            return None;
        }
    }
    let mode = match args.next() {
        None => LaunchMode::Decoder,
        #[cfg(feature = "worker-boundary-probe")]
        Some(arg) if arg == "--boundary-probe" => LaunchMode::BoundaryProbe,
        #[cfg(feature = "worker-boundary-probe")]
        Some(arg) if arg == "--lifecycle-probe" => LaunchMode::LifecycleProbe,
        #[cfg(feature = "worker-boundary-probe")]
        Some(arg) if arg == "--lifecycle-stall-connect" => LaunchMode::StallConnect,
        #[cfg(feature = "worker-boundary-probe")]
        Some(arg) if arg == "--lifecycle-stall-init" => LaunchMode::StallInit,
        #[cfg(feature = "worker-boundary-probe")]
        Some(arg) if arg == "--worker-test-early-exit" => LaunchMode::EarlyExit,
        _ => return None,
    };
    args.next()
        .is_none()
        .then_some((challenge, locations, mode))
}

#[cfg(feature = "worker-boundary-probe")]
fn is_probe_sentinel() -> bool {
    let mut args = std::env::args_os().skip(1);
    args.next().as_deref() == Some(std::ffi::OsStr::new("--worker-test-child-sentinel"))
        && args.next().is_none()
}

#[cfg(feature = "worker-boundary-probe")]
// Microsoft Win32 header: `ERROR_CHILD_PROCESS_BLOCKED` (367), “The process creation has been blocked.”
const ERROR_CHILD_PROCESS_BLOCKED: i32 = 367;

#[cfg(feature = "worker-boundary-probe")]
fn run_boundary_access_probe(
    mut pipe: impl Read,
) -> Result<([u8; super::network_probe::REPLY_BYTES], bool), Error> {
    const HEADER: usize = 14;
    const MAX_UNITS: usize = (4096 - HEADER) / 2;
    let mut header = [0u8; HEADER];
    pipe.read_exact(&mut header).map_err(|_| UNAVAILABLE)?;
    if header[..8].iter().any(|byte| *byte != 0) {
        return Err(UNAVAILABLE);
    }
    let port = u16::from_le_bytes(header[8..10].try_into().map_err(|_| UNAVAILABLE)?);
    let units = u32::from_le_bytes(header[10..14].try_into().map_err(|_| UNAVAILABLE)?) as usize;
    if port == 0 || units == 0 || units > MAX_UNITS {
        return Err(UNAVAILABLE);
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(units * 2)
        .map_err(|_| Error::AllocationFailed)?;
    bytes.resize(units * 2, 0);
    pipe.read_exact(&mut bytes).map_err(|_| UNAVAILABLE)?;
    let wide: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .collect();
    if wide.contains(&0) {
        return Err(UNAVAILABLE);
    }
    let path = std::path::PathBuf::from(OsString::from_wide(&wide));
    if !path.is_absolute() {
        return Err(UNAVAILABLE);
    }

    let mut reply = [0u8; super::network_probe::REPLY_BYTES];
    let mut denied = 0u32;
    match std::fs::File::open(&path) {
        Ok(file) => drop(file),
        Err(error) => {
            if record_probe_status(&mut reply, 0, Some(&error), false) {
                denied |= 1;
            }
        }
    }
    match std::fs::OpenOptions::new().write(true).open(&path) {
        Ok(file) => drop(file),
        Err(error) => {
            if record_probe_status(&mut reply, 1, Some(&error), false) {
                denied |= 2;
            }
        }
    }
    let (status, code) = probe_loopback_connect(port);
    if record_probe_value(&mut reply, 2, status, code) {
        denied |= 4;
    }
    let executable = std::env::current_exe().map_err(|_| UNAVAILABLE)?;
    match Command::new(executable)
        .arg("--worker-test-child-sentinel")
        .spawn()
    {
        Err(error) => {
            if record_probe_status(&mut reply, 3, Some(&error), true) {
                denied |= 8;
            }
        }
        Ok(mut child) => {
            record_probe_status(&mut reply, 3, None, true);
            // Only this probe executable is spawned. Its sentinel mode is bounded and
            // immediately killed/reaped if process creation is permitted.
            child.kill().map_err(|_| UNAVAILABLE)?;
            child.wait().map_err(|_| UNAVAILABLE)?;
        }
    }
    let (status, code) = probe_dns_resolve(super::network_probe::DNS_PROBE_NAME);
    if record_probe_value(&mut reply, 4, status, code) {
        denied |= 16;
    }
    let (status, code) = probe_nested_media_open(&path);
    if record_probe_value(&mut reply, 5, status, code) {
        denied |= 32;
    }
    reply[..4].copy_from_slice(&denied.to_le_bytes());
    // Statuses 1..=23 refer to connect results or an attempt still pending at the
    // deadline; 24..=28 are setup/observation errors, not a diagnosed connect failure.
    Ok((reply, matches!(status, 1..=23)))
}

#[cfg(feature = "worker-boundary-probe")]
fn record_probe_status(
    reply: &mut [u8; super::network_probe::REPLY_BYTES],
    index: usize,
    error: Option<&std::io::Error>,
    child_process: bool,
) -> bool {
    let (kind, code) = probe_io_outcome(error, child_process);
    record_probe_value(reply, index, kind, code)
}

#[cfg(feature = "worker-boundary-probe")]
fn probe_io_outcome(error: Option<&std::io::Error>, child_process: bool) -> (u8, u32) {
    match error {
        None => (0, 0),
        Some(error) => {
            let raw_code = error.raw_os_error();
            let kind = if child_process {
                if raw_code == Some(ERROR_CHILD_PROCESS_BLOCKED) {
                    20
                } else {
                    probe_error_kind(error.kind())
                }
            } else if error.kind() == std::io::ErrorKind::PermissionDenied {
                1
            } else {
                probe_error_kind(error.kind())
            };
            (kind, raw_code.map_or(u32::MAX, |code| code as u32))
        }
    }
}

/// Resolves `name` through the OS resolver. Only an explicit `WSAEACCES` refusal is a
/// denial; resolution success is an escape, and every other resolver failure
/// (host not found, try again, no recovery) is inconclusive because it is
/// indistinguishable from an offline resolver.
#[cfg(feature = "worker-boundary-probe")]
fn probe_dns_resolve(name: &str) -> (u8, u32) {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut started = false;
    let result = (|| {
        let mut data: WSADATA = unsafe { std::mem::zeroed() };
        let startup = unsafe { WSAStartup(0x0202, &mut data) };
        if startup != 0 {
            return probe_wsa_failure(WsaProbeFailure::Startup, startup);
        }
        started = true;
        let mut hints: ADDRINFOW = unsafe { std::mem::zeroed() };
        hints.ai_family = AF_INET as i32;
        hints.ai_socktype = SOCK_STREAM;
        hints.ai_protocol = IPPROTO_TCP;
        let mut found: *mut ADDRINFOW = std::ptr::null_mut();
        // SAFETY: `wide` is NUL terminated and outlives the call; `found` receives an
        // allocation owned by the resolver that is released below.
        let code = unsafe { GetAddrInfoW(wide.as_ptr(), std::ptr::null(), &hints, &mut found) };
        if code == 0 {
            if !found.is_null() {
                unsafe { FreeAddrInfoW(found) };
            }
            return (0, 0);
        }
        (probe_dns_error_kind(code), code as u32)
    })();
    if started {
        unsafe {
            WSACleanup();
        }
    }
    result
}

#[cfg(feature = "worker-boundary-probe")]
fn probe_dns_error_kind(code: i32) -> u8 {
    match code {
        WSAEACCES => 1,
        WSAHOST_NOT_FOUND => 29,
        WSATRY_AGAIN => 30,
        WSANO_RECOVERY => 31,
        WSANO_DATA => 32,
        _ => 19,
    }
}

/// Opens the sibling "nested media" reference of the approved sentinel and enumerates its
/// directory, as a playlist/concat demuxer would. Both must be refused by the OS; the
/// first outcome that is not a permission denial is reported instead.
#[cfg(feature = "worker-boundary-probe")]
fn probe_nested_media_open(approved: &std::path::Path) -> (u8, u32) {
    let mut nested = approved.as_os_str().to_owned();
    nested.push(super::network_probe::NESTED_MEDIA_SUFFIX);
    let nested = std::path::PathBuf::from(nested);
    let opened = probe_io_outcome(std::fs::File::open(&nested).err().as_ref(), false);
    if opened.0 != 1 {
        return opened;
    }
    match approved.parent() {
        Some(parent) => match std::fs::read_dir(parent) {
            Ok(_) => (0, 0),
            Err(error) => {
                let listed = probe_io_outcome(Some(&error), false);
                if listed.0 == 1 { opened } else { listed }
            }
        },
        None => (19, u32::MAX),
    }
}

#[cfg(feature = "worker-boundary-probe")]
fn record_probe_value(
    reply: &mut [u8; super::network_probe::REPLY_BYTES],
    index: usize,
    kind: u8,
    code: u32,
) -> bool {
    let offset = 4 + index * 5;
    reply[offset] = kind;
    reply[offset + 1..offset + 5].copy_from_slice(&code.to_le_bytes());
    kind == 1 || kind == 20
}

#[cfg(feature = "worker-boundary-probe")]
fn probe_error_kind(kind: std::io::ErrorKind) -> u8 {
    use std::io::ErrorKind;
    match kind {
        ErrorKind::TimedOut => 2,
        ErrorKind::WouldBlock => 3,
        ErrorKind::NotFound => 4,
        ErrorKind::ConnectionRefused => 5,
        ErrorKind::ConnectionReset => 6,
        ErrorKind::ConnectionAborted => 7,
        ErrorKind::NotConnected => 8,
        ErrorKind::AddrInUse => 9,
        ErrorKind::AddrNotAvailable => 10,
        ErrorKind::BrokenPipe => 11,
        ErrorKind::AlreadyExists => 12,
        ErrorKind::InvalidInput => 13,
        ErrorKind::InvalidData => 14,
        ErrorKind::WriteZero => 15,
        ErrorKind::Interrupted => 16,
        ErrorKind::UnexpectedEof => 17,
        ErrorKind::OutOfMemory => 18,
        _ => 19,
    }
}
#[cfg(feature = "worker-boundary-probe")]
fn probe_loopback_connect(port: u16) -> (u8, u32) {
    probe_loopback_connect_with_timeout(
        port,
        TIMEVAL {
            tv_sec: 0,
            tv_usec: 500_000,
        },
    )
}

#[cfg(feature = "worker-boundary-probe")]
fn probe_loopback_connect_with_timeout(port: u16, timeout: TIMEVAL) -> (u8, u32) {
    let mut started = false;
    let mut probe_socket = INVALID_SOCKET;
    let result = (|| {
        let mut data: WSADATA = unsafe { std::mem::zeroed() };
        let startup = unsafe { WSAStartup(0x0202, &mut data) };
        if startup != 0 {
            return probe_wsa_failure(WsaProbeFailure::Startup, startup);
        }
        started = true;

        probe_socket = unsafe { socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP) };
        if probe_socket == INVALID_SOCKET {
            let code = unsafe { WSAGetLastError() };
            return probe_wsa_failure(WsaProbeFailure::Socket, code);
        }

        let mut nonblocking = 1;
        if unsafe { ioctlsocket(probe_socket, FIONBIO, &mut nonblocking) } == -1 {
            let code = unsafe { WSAGetLastError() };
            return probe_wsa_failure(WsaProbeFailure::Nonblocking, code);
        }

        let address = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: port.to_be(),
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes([127, 0, 0, 1]),
                },
            },
            sin_zero: [0; 8],
        };
        let connect_result = unsafe {
            connect(
                probe_socket,
                (&address as *const SOCKADDR_IN).cast(),
                std::mem::size_of::<SOCKADDR_IN>() as i32,
            )
        };
        if connect_result == 0 {
            return (0, 0);
        }
        let initial_error = unsafe { WSAGetLastError() };
        if initial_error != WSAEWOULDBLOCK
            && initial_error != WSAEINPROGRESS
            && initial_error != WSAEALREADY
        {
            return probe_wsa_failure(WsaProbeFailure::Connect, initial_error);
        }

        let mut writable = FD_SET {
            fd_count: 1,
            fd_array: [probe_socket; 64],
        };
        // A failed nonblocking connect is reported in exceptfds, not writefds.
        // https://learn.microsoft.com/en-us/windows/win32/api/winsock2/nf-winsock2-select
        let mut exceptional = FD_SET {
            fd_count: 1,
            fd_array: [probe_socket; 64],
        };
        let selected = unsafe {
            select(
                0,
                std::ptr::null_mut(),
                &mut writable,
                &mut exceptional,
                &timeout,
            )
        };
        if selected == 0 {
            // Pending until timeout is deliberately not counted as an OS denial.
            return (21, initial_error as u32);
        }
        if selected == -1 {
            let code = unsafe { WSAGetLastError() };
            return probe_wsa_failure(WsaProbeFailure::Select, code);
        }

        let mut socket_error = 0i32;
        let mut socket_error_size = std::mem::size_of::<i32>() as i32;
        let option_result = unsafe {
            getsockopt(
                probe_socket,
                SOL_SOCKET,
                SO_ERROR,
                (&mut socket_error as *mut i32).cast(),
                &mut socket_error_size,
            )
        };
        if option_result == -1 {
            let code = unsafe { WSAGetLastError() };
            return probe_wsa_failure(WsaProbeFailure::SocketErrorQuery, code);
        }
        if socket_error == 0 {
            (0, 0)
        } else {
            probe_wsa_failure(WsaProbeFailure::Connect, socket_error)
        }
    })();

    if probe_socket != INVALID_SOCKET {
        unsafe {
            closesocket(probe_socket);
        }
    }
    if started {
        unsafe {
            WSACleanup();
        }
    }
    result
}

#[cfg(feature = "worker-boundary-probe")]
#[derive(Clone, Copy)]
enum WsaProbeFailure {
    Startup,
    Socket,
    Nonblocking,
    Select,
    SocketErrorQuery,
    Connect,
}

#[cfg(feature = "worker-boundary-probe")]
fn probe_wsa_failure(stage: WsaProbeFailure, code: i32) -> (u8, u32) {
    let status = match stage {
        WsaProbeFailure::Startup => 24,
        WsaProbeFailure::Socket => 25,
        WsaProbeFailure::Nonblocking => 26,
        WsaProbeFailure::Select => 27,
        WsaProbeFailure::SocketErrorQuery => 28,
        // Only a connect error or a successfully queried SO_ERROR describes the
        // connection attempt itself. Failures in setup or observation do not.
        WsaProbeFailure::Connect => probe_wsa_error_kind(code),
    };
    (status, code as u32)
}

#[cfg(feature = "worker-boundary-probe")]
fn probe_wsa_error_kind(code: i32) -> u8 {
    match code {
        WSAEACCES => 1,
        WSAETIMEDOUT => 2,
        WSAEWOULDBLOCK => 3,
        WSAECONNREFUSED => 5,
        WSAEINPROGRESS => 22,
        WSAEALREADY => 23,
        _ => 19,
    }
}

fn startup_failure(stage: u32) -> i32 {
    #[cfg(feature = "worker-diagnostics")]
    {
        // Fixed stage IDs plus bounded Win32 status only; no caller data enters the code.
        stage as i32
    }
    #[cfg(not(feature = "worker-diagnostics"))]
    {
        let _ = stage;
        1
    }
}
#[cfg(feature = "worker-boundary-probe")]
pub(super) struct CodecProbe {
    ready: OwnedHandle,
    cap: usize,
}

#[cfg(feature = "worker-boundary-probe")]
impl CodecProbe {
    pub(super) fn enter(&self) -> Result<(), Error> {
        // This is called synchronously by FFmpeg while its first frame allocation is in flight.
        if self.cap == usize::MAX {
            let mut count = 0u64;
            if unsafe { SetEvent(self.ready.as_raw_handle()) } != 0 {
                loop {
                    count = count.wrapping_add(1);
                    std::hint::black_box(count);
                }
            }
            return Err(UNAVAILABLE);
        }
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

pub(super) fn run_session(
    snapshot: Snapshot,
    mut input: impl Read,
    mut output: impl Write,
    #[cfg(feature = "worker-boundary-probe")] probe: Option<CodecProbe>,
) -> Result<(), Error> {
    let bytes = snapshot.bytes();
    let mut init = [0; INIT_LEN];
    input.read_exact(&mut init).map_err(|_| UNAVAILABLE)?;
    if &init[..4] != b"AV01" {
        return Err(UNAVAILABLE);
    }
    let max_width = u32::from_le_bytes(init[4..8].try_into().map_err(|_| UNAVAILABLE)?);
    let max_height = u32::from_le_bytes(init[8..12].try_into().map_err(|_| UNAVAILABLE)?);
    let metadata = header_metadata(&bytes[..FILE_HEADER], max_width, max_height)?;
    let io = Io {
        snapshot,
        pos: Cell::new(0),
        fault: Cell::new(None),
        metadata,
        max_width,
        max_height,
        #[cfg(feature = "worker-boundary-probe")]
        probe,
    };
    let mut decoder = Decoder::open(&io)?;
    write(&mut output, &[0])?;
    output.flush().map_err(|_| UNAVAILABLE)?;
    let mut command = [0];
    let mut have_frame = false;
    while input.read(&mut command).map_err(|_| UNAVAILABLE)? != 0 {
        match command[0] {
            RECEIVE => {
                let result = decoder.receive()?;
                have_frame = matches!(&result, Received::Frame(_));
                match result {
                    Received::Frame(frame) => {
                        write(&mut output, &[1])?;
                        write(&mut output, &encode_metadata(frame))?;
                    }
                    Received::NeedInput => write(&mut output, &[2])?,
                    Received::Eof => write(&mut output, &[3])?,
                }
            }
            SEND if !have_frame => {
                let mut offset = [0; 8];
                input.read_exact(&mut offset).map_err(|_| UNAVAILABLE)?;
                let offset =
                    usize::try_from(u64::from_le_bytes(offset)).map_err(|_| UNAVAILABLE)?;
                let expected = record(
                    io.snapshot.bytes(),
                    metadata.codec,
                    pixel_count(metadata),
                    offset,
                )?
                .ok_or(INVALID_DATA)?;
                decoder.send(expected)?;
                write(&mut output, &[0])?;
            }
            COPY if have_frame => {
                decoder.copy_frame(&mut output)?;
                write(&mut output, &[0])?;
                have_frame = false;
            }
            END_INPUT if !have_frame => {
                decoder.end_input()?;
                write(&mut output, &[0])?;
            }
            REWIND => {
                decoder.rewind()?;
                have_frame = false;
                write(&mut output, &[0])?;
            }
            _ => return Err(UNAVAILABLE),
        }
        output.flush().map_err(|_| UNAVAILABLE)?;
    }
    Ok(())
}

fn write(output: &mut impl Write, bytes: &[u8]) -> Result<(), Error> {
    output.write_all(bytes).map_err(|_| UNAVAILABLE)
}

struct Io {
    snapshot: Snapshot,
    pos: Cell<usize>,
    fault: Cell<Option<Error>>,
    metadata: VideoStreamMetadata,
    max_width: u32,
    max_height: u32,
    #[cfg(feature = "worker-boundary-probe")]
    probe: Option<CodecProbe>,
}

impl Io {
    fn fail(&self, error: Error) {
        if self.fault.get().is_none() || error == Error::PermissionDenied {
            self.fault.set(Some(error));
        }
    }

    fn dimensions(&self, width: c_int, height: c_int) -> Result<(), Error> {
        if width <= 0 || height <= 0 {
            return Err(INVALID_DATA);
        }
        if width as u32 > self.max_width || height as u32 > self.max_height {
            return Err(RASTER_LIMIT);
        }
        if width as u32 != self.metadata.width || height as u32 != self.metadata.height {
            return Err(UNSUPPORTED);
        }
        Ok(())
    }
}

struct Decoder<'a> {
    io: &'a Io,
    format: *mut av::AVFormatContext,
    avio: *mut av::AVIOContext,
    codec: *mut av::AVCodecContext,
    frame: *mut av::AVFrame,
    packet: *mut av::AVPacket,
}

impl Decoder<'_> {
    fn open(io: &Io) -> Result<Decoder<'_>, Error> {
        let mut decoder = Decoder {
            io,
            format: ptr::null_mut(),
            avio: ptr::null_mut(),
            codec: ptr::null_mut(),
            frame: ptr::null_mut(),
            packet: ptr::null_mut(),
        };
        let opaque = ptr::from_ref(io).cast_mut().cast();
        // SAFETY: every native allocation is either already owned by `decoder` or is freed
        // before returning. `io` outlives FFmpeg contexts and all synchronous callbacks. All
        // fields accessed below are part of the exact linked n9.1 C API.
        unsafe {
            if !restricted_build() {
                return Err(UNAVAILABLE);
            }
            let demuxer = av::av_find_input_format(c"ivf".as_ptr());
            if demuxer.is_null() {
                return Err(UNAVAILABLE);
            }
            let bytes = av::av_malloc(IO_BYTES as usize).cast::<u8>();
            if bytes.is_null() {
                return Err(Error::AllocationFailed);
            }
            decoder.avio = av::avio_alloc_context(
                bytes,
                IO_BYTES,
                0,
                opaque,
                Some(read_packet),
                None,
                Some(seek),
            );
            if decoder.avio.is_null() {
                av::av_free(bytes.cast());
                return Err(Error::AllocationFailed);
            }
            decoder.format = av::avformat_alloc_context();
            if decoder.format.is_null() {
                return Err(Error::AllocationFailed);
            }
            (*decoder.format).pb = decoder.avio;
            (*decoder.format).flags |= (av::AVFMT_FLAG_CUSTOM_IO
                | av::AVFMT_FLAG_NOPARSE
                | av::AVFMT_FLAG_NOFILLIN) as c_int;
            (*decoder.format).opaque = opaque;
            (*decoder.format).io_open = Some(deny_open);
            (*decoder.format).max_streams = 1;
            // No URL string or probing (including avformat_find_stream_info) is used.
            let status =
                av::avformat_open_input(&mut decoder.format, ptr::null(), demuxer, ptr::null_mut());
            decoder.status(status)?;
            if (*decoder.format).nb_streams != 1 || (*decoder.format).streams.is_null() {
                return Err(INVALID_DATA);
            }
            let stream = *(*decoder.format).streams;
            if stream.is_null() || (*stream).codecpar.is_null() {
                return Err(INVALID_DATA);
            }
            let codecpar = (*stream).codecpar;
            io.dimensions((*codecpar).width, (*codecpar).height)?;
            let id = match io.metadata.codec {
                VideoCodec::Vp8 => AVCodecID::AV_CODEC_ID_VP8,
                VideoCodec::Vp9 => AVCodecID::AV_CODEC_ID_VP9,
            };
            if (*codecpar).codec_id != id {
                return Err(INVALID_DATA);
            }
            let codec = av::avcodec_find_decoder(id);
            if codec.is_null() {
                return Err(UNAVAILABLE);
            }
            decoder.codec = av::avcodec_alloc_context3(codec);
            if decoder.codec.is_null() {
                return Err(Error::AllocationFailed);
            }
            decoder.status(av::avcodec_parameters_to_context(decoder.codec, codecpar))?;
            (*decoder.codec).opaque = opaque;
            (*decoder.codec).thread_count = 1;
            (*decoder.codec).thread_type = 0;
            (*decoder.codec).pkt_timebase = (*stream).time_base;
            // ff_get_buffer uses aligned width in its pixel-cap check. Exact width and
            // height are also checked in get_format/get_buffer before CPU frame decoding.
            (*decoder.codec).max_pixels =
                i64::from(io.metadata.width.next_multiple_of(64)) * i64::from(io.metadata.height);
            (*decoder.codec).err_recognition =
                (av::AV_EF_EXPLODE | av::AV_EF_BITSTREAM | av::AV_EF_BUFFER) as c_int;
            (*decoder.codec).error_concealment = 0;
            (*decoder.codec).get_format = Some(get_format);
            (*decoder.codec).get_buffer2 = Some(get_buffer);
            decoder.status(av::avcodec_open2(decoder.codec, codec, ptr::null_mut()))?;
            decoder.frame = av::av_frame_alloc();
            decoder.packet = av::av_packet_alloc();
            if decoder.frame.is_null() || decoder.packet.is_null() {
                return Err(Error::AllocationFailed);
            }
        }
        Ok(decoder)
    }

    fn status(&self, status: c_int) -> Result<(), Error> {
        if let Some(error) = self.io.fault.get() {
            return Err(error);
        }
        match status {
            0.. => Ok(()),
            DENIED | av::AVERROR_PROTOCOL_NOT_FOUND => Err(Error::PermissionDenied),
            x if x == av::AVERROR(libc::ENOMEM) => Err(Error::AllocationFailed),
            av::AVERROR_PATCHWELCOME | av::AVERROR_DECODER_NOT_FOUND => Err(UNSUPPORTED),
            _ => Err(INVALID_DATA),
        }
    }

    fn send(&mut self, record: Record) -> Result<(), Error> {
        // SAFETY: this decoder exclusively owns open contexts and a reusable packet. No slices
        // into the packet are retained; avcodec_send_packet either takes a reference or fails.
        unsafe {
            av::av_packet_unref(self.packet);
            self.status(av::av_read_frame(self.format, self.packet))?;
            let packet = &*self.packet;
            if packet.stream_index != 0
                || packet.pos != record.start as i64
                || packet.size as usize != record.size
                || packet.pts != record.pts
                || packet.flags & av::AV_PKT_FLAG_CORRUPT as c_int != 0
            {
                return Err(INVALID_DATA);
            }
            let status = av::avcodec_send_packet(self.codec, self.packet);
            av::av_packet_unref(self.packet);
            self.status(status)
        }
    }

    fn receive(&mut self) -> Result<Received, Error> {
        // SAFETY: receive replaces the previous frame's refs, with no borrowed views outstanding.
        let status = unsafe { av::avcodec_receive_frame(self.codec, self.frame) };
        if self.io.fault.get().is_some() {
            self.status(status)?;
        }
        match status {
            NO_DATA => Ok(Received::NeedInput),
            av::AVERROR_EOF => Ok(Received::Eof),
            _ => {
                self.status(status)?;
                // SAFETY: the successful result initialized this frame; only read access follows.
                let frame = unsafe { &*self.frame };
                self.io.dimensions(frame.width, frame.height)?;
                if frame.flags & (av::AV_FRAME_FLAG_CORRUPT | av::AV_FRAME_FLAG_INTERLACED) as c_int
                    != 0
                    || frame.decode_error_flags != 0
                {
                    return Err(INVALID_DATA);
                }
                let source_color = source_color(frame)?;
                Ok(Received::Frame(VideoFrameMetadata {
                    pts: (frame.pts != i64::MIN).then_some(frame.pts),
                    duration: (frame.duration > 0).then_some(frame.duration),
                    time_base: self.io.metadata.time_base,
                    source_orientation: self.io.metadata.orientation,
                    source_color,
                }))
            }
        }
    }

    fn end_input(&mut self) -> Result<(), Error> {
        // SAFETY: a null packet is FFmpeg's documented drain signal.
        let status = unsafe { av::avcodec_send_packet(self.codec, ptr::null()) };
        self.status(status)
    }

    fn rewind(&mut self) -> Result<(), Error> {
        // SAFETY: all contexts live, and this is an explicit IVF offset inside the same handle.
        unsafe {
            av::av_frame_unref(self.frame);
            av::av_packet_unref(self.packet);
            av::avcodec_flush_buffers(self.codec);
            self.status(av::avformat_flush(self.format))?;
            if av::avio_seek(self.avio, FILE_HEADER as i64, libc::SEEK_SET) != FILE_HEADER as i64 {
                return Err(self.io.fault.get().unwrap_or(INVALID_DATA));
            }
        }
        Ok(())
    }

    fn copy_frame(&mut self, output: &mut impl Write) -> Result<(), Error> {
        // SAFETY: the worker protocol calls copy only after receive initialized this frame,
        // before unref or another native operation. Frame storage stays alive through the copy.
        copy_frame(unsafe { &*self.frame }, output)
    }
}

fn copy_frame(frame: &av::AVFrame, output: &mut impl Write) -> Result<(), Error> {
    let width = frame.width as usize;
    let height = frame.height as usize;
    let y = plane(frame, 0, width, height)?;
    let u = plane(frame, 1, width.div_ceil(2), height.div_ceil(2))?;
    let v = plane(frame, 2, width.div_ceil(2), height.div_ceil(2))?;
    let color = source_color(frame)?;
    let coefficients = Coefficients::new(color);
    let mut chunk = [0; 3 * 256];
    write(output, &[0])?;
    for row in 0..height {
        let luma = y.row(row);
        let chroma_u = u.row(row / 2);
        let chroma_v = v.row(row / 2);
        for (block, source) in luma.chunks(256).enumerate() {
            for (index, (&sample, rgb)) in source
                .iter()
                .zip(chunk.as_chunks_mut::<3>().0.iter_mut())
                .enumerate()
            {
                let col = block * 128 + index / 2;
                coefficients.convert(sample, chroma_u[col], chroma_v[col], rgb);
            }
            write(output, &chunk[..source.len() * 3])?;
        }
    }
    Ok(())
}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        // SAFETY: all slots are owned, nullable FFmpeg handles. Custom I/O is not closed by
        // avformat_close_input; free the *current* AVIO buffer, not its original address.
        unsafe {
            av::av_frame_free(&mut self.frame);
            av::av_packet_free(&mut self.packet);
            av::avcodec_free_context(&mut self.codec);
            av::avformat_close_input(&mut self.format);
            if !self.avio.is_null() {
                av::av_freep(ptr::addr_of_mut!((*self.avio).buffer).cast());
                av::avio_context_free(&mut self.avio);
            }
        }
    }
}

enum Received {
    Frame(VideoFrameMetadata),
    NeedInput,
    Eof,
}

unsafe fn restricted_build() -> bool {
    // SAFETY: version/config and component queries borrow only library-owned immutable data.
    unsafe {
        av::av_log_set_level(av::AV_LOG_QUIET);
        if av::avcodec_version() != 0x3f1864
            || av::avformat_version() != 0x3f1064
            || av::avutil_version() != 0x3d1364
        {
            return false;
        }
        let license = av::avutil_license();
        let configuration = av::avformat_configuration();
        if license.is_null()
            || configuration.is_null()
            || CStr::from_ptr(license).to_bytes() != b"LGPL version 2.1 or later"
        {
            return false;
        }
        let configuration = CStr::from_ptr(configuration).to_bytes();
        let uses = |flag: &[u8]| {
            configuration
                .split(u8::is_ascii_whitespace)
                .any(|word| word == flag)
        };
        for required in [
            b"--disable-all".as_slice(),
            b"--disable-autodetect",
            b"--disable-network",
            b"--disable-protocols",
            b"--disable-pthreads",
            b"--disable-w32threads",
            b"--disable-os2threads",
            b"--disable-hwaccels",
            b"--disable-x86asm",
            b"--enable-demuxer=ivf",
        ] {
            if !uses(required) {
                return false;
            }
        }
        // Configure shell-quotes list values containing commas in the reported string.
        if !uses(b"--enable-decoder='vp8,vp9'") && !uses(b"--enable-decoder=vp8,vp9") {
            return false;
        }
        for output in [0, 1] {
            let mut opaque = ptr::null_mut();
            if !av::avio_enum_protocols(&mut opaque, output).is_null() {
                return false;
            }
        }
        true
    }
}

unsafe extern "C" fn deny_open(
    format: *mut av::AVFormatContext,
    _: *mut *mut av::AVIOContext,
    _: *const c_char,
    _: c_int,
    _: *mut *mut av::AVDictionary,
) -> c_int {
    // SAFETY: FFmpeg preserves the caller's opaque pointer even in any nested context.
    let io = unsafe { &*((*format).opaque.cast::<Io>()) };
    io.fail(Error::PermissionDenied);
    DENIED
}

unsafe extern "C" fn read_packet(opaque: *mut c_void, target: *mut u8, size: c_int) -> c_int {
    // SAFETY: this is the live Io pointer provided to avio_alloc_context by Decoder::open.
    let io = unsafe { &*opaque.cast::<Io>() };
    if size <= 0 || target.is_null() {
        return BAD_DATA;
    }
    let bytes = io.snapshot.bytes();
    let start = io.pos.get();
    let Some(source) = bytes.get(start..) else {
        return BAD_DATA;
    };
    let count = source.len().min(size.min(IO_BYTES) as usize);
    if count == 0 {
        return av::AVERROR_EOF;
    }
    // SAFETY: source is an initialized subslice, target is FFmpeg's disjoint writable
    // allocation of at least `size` bytes. No Rust slice of uninitialized buffer is created.
    unsafe { ptr::copy_nonoverlapping(source.as_ptr(), target, count) };
    io.pos.set(start + count);
    count as c_int
}

unsafe extern "C" fn seek(opaque: *mut c_void, at: i64, whence: c_int) -> i64 {
    // SAFETY: the Io pointer lives for every call through this AVIOContext.
    let io = unsafe { &*opaque.cast::<Io>() };
    let len = io.snapshot.bytes().len() as i64;
    let mode = whence & !(av::AVSEEK_FORCE as c_int);
    if mode == av::AVSEEK_SIZE as c_int {
        return len;
    }
    let base = match mode {
        libc::SEEK_SET => 0,
        libc::SEEK_CUR => io.pos.get() as i64,
        libc::SEEK_END => len,
        _ => {
            io.fail(INVALID_DATA);
            return i64::from(BAD_DATA);
        }
    };
    if let Some(next) = base
        .checked_add(at)
        .filter(|&offset| (0..=len).contains(&offset))
    {
        io.pos.set(next as usize);
        next
    } else {
        io.fail(INVALID_DATA);
        i64::from(BAD_DATA)
    }
}

unsafe extern "C" fn get_format(
    context: *mut av::AVCodecContext,
    formats: *const AVPixelFormat,
) -> AVPixelFormat {
    // SAFETY: FFmpeg supplies a live context and a nonempty sentinel-terminated pixel format
    // list; in this reviewed native build VP8/VP9 each supply exactly one CPU format.
    let context = unsafe { &*context };
    let io = unsafe { &*context.opaque.cast::<Io>() };
    if let Err(error) = io.dimensions(context.width, context.height) {
        io.fail(error);
        return AVPixelFormat::AV_PIX_FMT_NONE;
    }
    if unsafe { *formats } != AVPixelFormat::AV_PIX_FMT_YUV420P {
        io.fail(PIXEL_FORMAT);
        return AVPixelFormat::AV_PIX_FMT_NONE;
    }
    AVPixelFormat::AV_PIX_FMT_YUV420P
}

unsafe extern "C" fn get_buffer(
    context: *mut av::AVCodecContext,
    frame: *mut av::AVFrame,
    flags: c_int,
) -> c_int {
    // SAFETY: FFmpeg supplies live context and frame pointers. Drop shared access to them
    // before calling the C API that initializes and mutates their buffer bookkeeping.
    let io = unsafe { &*((*context).opaque.cast::<Io>()) };
    if let Err(error) = unsafe { io.dimensions((*frame).width, (*frame).height) } {
        io.fail(error);
        return BAD_DATA;
    }
    #[cfg(feature = "worker-boundary-probe")]
    if let Some(probe) = &io.probe
        && let Err(error) = probe.enter()
    {
        io.fail(error);
        return av::AVERROR(libc::ENOMEM);
    }
    unsafe { av::avcodec_default_get_buffer2(context, frame, flags) }
}

fn source_color(frame: &av::AVFrame) -> Result<VideoSourceColor, Error> {
    if frame.format != AVPixelFormat::AV_PIX_FMT_YUV420P as c_int {
        return Err(PIXEL_FORMAT);
    }
    let matrix = match frame.colorspace {
        AVColorSpace::AVCOL_SPC_UNSPECIFIED => VideoColorMatrix::Unspecified,
        AVColorSpace::AVCOL_SPC_BT470BG => VideoColorMatrix::Bt470Bg,
        AVColorSpace::AVCOL_SPC_SMPTE170M => VideoColorMatrix::Smpte170M,
        AVColorSpace::AVCOL_SPC_BT709 => VideoColorMatrix::Bt709,
        _ => return Err(COLOR),
    };
    let range = match frame.color_range {
        AVColorRange::AVCOL_RANGE_UNSPECIFIED => VideoColorRange::Unspecified,
        AVColorRange::AVCOL_RANGE_MPEG => VideoColorRange::Limited,
        AVColorRange::AVCOL_RANGE_JPEG => VideoColorRange::Full,
        _ => return Err(COLOR),
    };
    let primaries = match frame.color_primaries {
        AVColorPrimaries::AVCOL_PRI_UNSPECIFIED => None,
        AVColorPrimaries::AVCOL_PRI_BT709 => Some(ColorPrimaries::Srgb),
        _ => return Err(COLOR),
    };
    let transfer = match frame.color_trc {
        AVColorTransferCharacteristic::AVCOL_TRC_UNSPECIFIED => None,
        AVColorTransferCharacteristic::AVCOL_TRC_IEC61966_2_1 => Some(TransferFunction::Srgb),
        _ => return Err(COLOR),
    };
    Ok(VideoSourceColor {
        matrix,
        range,
        primaries,
        transfer,
    })
}

struct Plane<'a> {
    start: *const u8,
    stride: usize,
    row_bytes: usize,
    rows: usize,
    _frame: std::marker::PhantomData<&'a av::AVFrame>,
}

impl Plane<'_> {
    fn row(&self, y: usize) -> &[u8] {
        assert!(y < self.rows);
        // SAFETY: the backing was checked while this frame was borrowed; each visible
        // row is initialized by the decoder, unlike any padding between rows.
        unsafe { slice::from_raw_parts(self.start.add(y * self.stride), self.row_bytes) }
    }
}

fn plane(
    frame: &av::AVFrame,
    index: usize,
    row_bytes: usize,
    rows: usize,
) -> Result<Plane<'_>, Error> {
    let stride = usize::try_from(frame.linesize[index]).map_err(|_| INVALID_DATA)?;
    if stride < row_bytes || rows == 0 {
        return Err(INVALID_DATA);
    }
    let required = stride
        .checked_mul(rows - 1)
        .and_then(|n| n.checked_add(row_bytes))
        .ok_or(Error::SizeOverflow)?;
    let start = frame.data[index];
    if start.is_null() || required > isize::MAX as usize {
        return Err(INVALID_DATA);
    }
    let address = start as usize;
    let end = address.checked_add(required).ok_or(Error::SizeOverflow)?;
    let has_backing = frame
        .buf
        .iter()
        .copied()
        .filter(|buffer| !buffer.is_null())
        .any(|buffer| {
            // SAFETY: native frame buffer refs are live until its next unref, and read-only here.
            let buffer = unsafe { &*buffer };
            let base = buffer.data as usize;
            !buffer.data.is_null()
                && base <= address
                && base
                    .checked_add(buffer.size)
                    .is_some_and(|limit| end <= limit)
        });
    if !has_backing {
        return Err(INVALID_DATA);
    }
    Ok(Plane {
        start,
        stride,
        row_bytes,
        rows,
        _frame: std::marker::PhantomData,
    })
}

struct Coefficients {
    yoffset: i32,
    yscale: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl Coefficients {
    fn new(color: VideoSourceColor) -> Self {
        // Fixed-point Y'CbCr-to-R'G'B', nearest 1/256, input chroma reconstructed by replication.
        // Unspecified metadata uses limited-range BT.601 and assumes sRGB output primaries/TRC.
        match (color.matrix, color.range) {
            (VideoColorMatrix::Bt709, VideoColorRange::Full) => Self {
                yoffset: 0,
                yscale: 256,
                rv: 403,
                gu: 48,
                gv: 120,
                bu: 475,
            },
            (VideoColorMatrix::Bt709, _) => Self {
                yoffset: 16,
                yscale: 298,
                rv: 459,
                gu: 55,
                gv: 136,
                bu: 541,
            },
            (_, VideoColorRange::Full) => Self {
                yoffset: 0,
                yscale: 256,
                rv: 359,
                gu: 88,
                gv: 183,
                bu: 454,
            },
            _ => Self {
                yoffset: 16,
                yscale: 298,
                rv: 409,
                gu: 100,
                gv: 208,
                bu: 516,
            },
        }
    }

    fn convert(&self, y: u8, cb: u8, cr: u8, rgb: &mut [u8]) {
        let y = (i32::from(y) - self.yoffset) * self.yscale;
        let cb = i32::from(cb) - 128;
        let cr = i32::from(cr) - 128;
        let clamp = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
        rgb[0] = clamp(y + self.rv * cr);
        rgb[1] = clamp(y - self.gu * cb - self.gv * cr);
        rgb[2] = clamp(y + self.bu * cb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_loopback_denial_requires_connect_error() {
        let mut reply = [0; super::super::network_probe::REPLY_BYTES];
        for (stage, expected) in [
            (WsaProbeFailure::Startup, 24),
            (WsaProbeFailure::Socket, 25),
            (WsaProbeFailure::Nonblocking, 26),
            (WsaProbeFailure::Select, 27),
            (WsaProbeFailure::SocketErrorQuery, 28),
        ] {
            let (status, code) = probe_wsa_failure(stage, WSAEACCES);
            assert_eq!((status, code), (expected, WSAEACCES as u32));
            assert!(!record_probe_value(&mut reply, 2, status, code));
        }
        // Both a direct connect error and a completed SO_ERROR use this path.
        let (status, code) = probe_wsa_failure(WsaProbeFailure::Connect, WSAEACCES);
        assert_eq!((status, code), (1, WSAEACCES as u32));
        assert!(record_probe_value(&mut reply, 2, status, code));
        let (status, code) = probe_wsa_failure(WsaProbeFailure::Connect, WSAECONNREFUSED);
        assert_eq!((status, code), (5, WSAECONNREFUSED as u32));
        assert!(!record_probe_value(&mut reply, 2, status, code));
    }

    #[test]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_dns_denial_requires_explicit_refusal() {
        let mut reply = [0; super::super::network_probe::REPLY_BYTES];
        for (code, expected, denial) in [
            (WSAEACCES, 1, true),
            (WSAHOST_NOT_FOUND, 29, false),
            (WSATRY_AGAIN, 30, false),
            (WSANO_RECOVERY, 31, false),
            (WSANO_DATA, 32, false),
            (WSAECONNREFUSED, 19, false),
        ] {
            let kind = probe_dns_error_kind(code);
            assert_eq!(kind, expected);
            assert_eq!(record_probe_value(&mut reply, 4, kind, code as u32), denial);
        }
        // Resolution success is an escape, never a denial.
        assert!(!record_probe_value(&mut reply, 4, 0, 0));
    }

    #[test]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_dns_probe_resolves_localhost_without_denial() {
        // Unrestricted positive control: the hosts file answers without any network access,
        // so a result of 0 proves the probe really invokes the resolver and reports success.
        assert_eq!(probe_dns_resolve("localhost"), (0, 0));
        let (status, code) = probe_dns_resolve(super::super::network_probe::DNS_PROBE_NAME);
        // Outside a sandbox the reserved `.invalid` name never yields an OS refusal.
        assert_ne!(status, 1, "unrestricted resolver refused with {code}");
    }

    #[test]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_nested_media_probe_reports_open_and_missing() {
        let dir = std::env::temp_dir();
        let approved = dir.join(format!(
            "asciiwall-sec002-nested-{}.bin",
            std::process::id()
        ));
        let mut nested = approved.as_os_str().to_owned();
        nested.push(super::super::network_probe::NESTED_MEDIA_SUFFIX);
        let nested = std::path::PathBuf::from(nested);
        let _ = std::fs::remove_file(&nested);
        // Missing sibling: a plain not-found, which is never counted as a denial.
        let (status, _) = probe_nested_media_open(&approved);
        assert_eq!(status, 4);
        std::fs::write(&nested, b"nested").unwrap();
        // Unrestricted open and directory listing succeed: an escape, not a denial.
        assert_eq!(probe_nested_media_open(&approved), (0, 0));
        let _ = std::fs::remove_file(&nested);
        let mut reply = [0; super::super::network_probe::REPLY_BYTES];
        assert!(!record_probe_value(&mut reply, 5, 0, 0));
        assert!(record_probe_value(&mut reply, 5, 1, 5));
    }

    #[test]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_child_probe_requires_explicit_blocked_error() {
        let mut reply = [0; super::super::network_probe::REPLY_BYTES];
        let access_denied = std::io::Error::from_raw_os_error(5);
        assert!(!record_probe_status(
            &mut reply,
            3,
            Some(&access_denied),
            true
        ));
        assert_ne!(reply[19], 1);
        assert_ne!(reply[19], 20);
        let blocked = std::io::Error::from_raw_os_error(ERROR_CHILD_PROCESS_BLOCKED);
        assert!(record_probe_status(&mut reply, 3, Some(&blocked), true));
        assert_eq!(reply[19], 20);
        assert_eq!(u32::from_le_bytes(reply[20..24].try_into().unwrap()), 367);
    }

    #[test]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_loopback_probe_distinguishes_success_from_refusal() {
        use std::net::{Ipv4Addr, TcpListener};
        use windows_sys::Win32::Networking::WinSock::{
            SO_EXCLUSIVEADDRUSE, bind, getsockname, setsockopt,
        };

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        assert_eq!(
            probe_loopback_connect(listener.local_addr().unwrap().port()),
            (0, 0)
        );

        // Keep an exclusively bound, non-listening socket alive: the port cannot be
        // stolen between discovering it and probing, and no unrelated service is used.
        struct Socket(windows_sys::Win32::Networking::WinSock::SOCKET);
        impl Drop for Socket {
            fn drop(&mut self) {
                unsafe {
                    closesocket(self.0);
                }
            }
        }
        let socket = Socket(unsafe { socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP) });
        assert_ne!(socket.0, INVALID_SOCKET);
        let exclusive = 1i32;
        assert_eq!(
            unsafe {
                setsockopt(
                    socket.0,
                    SOL_SOCKET,
                    SO_EXCLUSIVEADDRUSE,
                    (&exclusive as *const i32).cast(),
                    std::mem::size_of::<i32>() as i32,
                )
            },
            0
        );
        let mut address = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: 0,
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes([127, 0, 0, 1]),
                },
            },
            sin_zero: [0; 8],
        };
        assert_eq!(
            unsafe {
                bind(
                    socket.0,
                    (&address as *const SOCKADDR_IN).cast(),
                    std::mem::size_of::<SOCKADDR_IN>() as i32,
                )
            },
            0
        );
        let mut address_size = std::mem::size_of::<SOCKADDR_IN>() as i32;
        assert_eq!(
            unsafe {
                getsockname(
                    socket.0,
                    (&mut address as *mut SOCKADDR_IN).cast(),
                    &mut address_size,
                )
            },
            0
        );
        // Windows may retransmit a refused SYN before reporting WSAECONNREFUSED;
        // give this local negative control a longer but still bounded wait.
        let timeout = TIMEVAL {
            tv_sec: 10,
            tv_usec: 0,
        };
        assert_eq!(
            probe_loopback_connect_with_timeout(u16::from_be(address.sin_port), timeout),
            (5, WSAECONNREFUSED as u32),
        );
    }

    #[test]
    fn boundary_contract_copies_padded_native_color_planes() {
        struct OwnedFrame(*mut av::AVFrame);
        impl Drop for OwnedFrame {
            fn drop(&mut self) {
                // SAFETY: the frame was allocated by FFmpeg and is freed exactly once.
                unsafe { av::av_frame_free(&mut self.0) };
            }
        }

        // SAFETY: the allocated frame is exclusively owned by this test. FFmpeg allocates
        // the backing buffers; the visible rows and their padding are initialized below.
        unsafe {
            let frame = OwnedFrame(av::av_frame_alloc());
            assert!(!frame.0.is_null());
            (*frame.0).width = 6;
            (*frame.0).height = 4;
            (*frame.0).format = AVPixelFormat::AV_PIX_FMT_YUV420P as c_int;
            (*frame.0).colorspace = AVColorSpace::AVCOL_SPC_BT709;
            (*frame.0).color_range = AVColorRange::AVCOL_RANGE_JPEG;
            assert_eq!(av::av_frame_get_buffer(frame.0, 32), 0);
            let native = &mut *frame.0;
            let y_rows = [[64u8; 6], [96; 6], [128; 6], [160; 6]];
            let u_rows = [[128u8, 160, 128], [128, 128, 160]];
            let v_rows = [[128u8, 128, 160], [160, 128, 128]];
            for (plane_index, rows, row_bytes) in [(0, 4, 6), (1, 2, 3), (2, 2, 3)] {
                let stride = usize::try_from(native.linesize[plane_index]).unwrap();
                assert!(
                    stride > row_bytes,
                    "fixture must actually have padded planes"
                );
                ptr::write_bytes(native.data[plane_index], 255, stride * rows);
            }
            for (index, row) in y_rows.iter().enumerate() {
                ptr::copy_nonoverlapping(
                    row.as_ptr(),
                    native.data[0].add(index * native.linesize[0] as usize),
                    row.len(),
                );
            }
            for (plane_index, rows) in [(1, &u_rows), (2, &v_rows)] {
                for (index, row) in rows.iter().enumerate() {
                    ptr::copy_nonoverlapping(
                        row.as_ptr(),
                        native.data[plane_index].add(index * native.linesize[plane_index] as usize),
                        row.len(),
                    );
                }
            }
            let expected = [
                [[64, 64, 64], [64, 58, 123], [114, 49, 64]],
                [[96, 96, 96], [96, 90, 155], [146, 81, 96]],
                [[178, 113, 128], [128, 128, 128], [128, 122, 187]],
                [[210, 145, 160], [160, 160, 160], [160, 154, 219]],
            ];
            let mut output = Vec::new();
            copy_frame(native, &mut output).unwrap();
            assert_eq!(output[0], 0);
            let pixels = &output[1..];
            assert_eq!(pixels.len(), 6 * 4 * 3);
            for (row_index, groups) in expected.iter().enumerate() {
                for (group_index, rgb) in groups.iter().enumerate() {
                    for pixel in 0..2 {
                        let offset = (row_index * 6 + group_index * 2 + pixel) * 3;
                        assert_eq!(
                            &pixels[offset..offset + 3],
                            rgb,
                            "row {row_index}, group {group_index}"
                        );
                    }
                }
            }
        }
    }
}
