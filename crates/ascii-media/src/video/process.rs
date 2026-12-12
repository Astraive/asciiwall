use std::{
    fs::File,
    io::Read,
    mem::{size_of, zeroed},
    os::windows::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{self, NonNull},
    slice,
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use super::windows_sandbox::AppContainer;
use ascii_core::{CancellationToken, Error};
#[cfg(test)]
use windows_sys::Win32::Foundation::DUPLICATE_SAME_ACCESS;
#[cfg(any(test, feature = "worker-diagnostics"))]
use windows_sys::Win32::System::Threading::GetExitCodeProcess;
use windows_sys::Win32::{
    Foundation::{
        DuplicateHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE,
        GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
    Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_FIRST_PIPE_INSTANCE,
        FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION,
        SECURITY_SQOS_PRESENT, WriteFile,
    },
    System::{
        Environment::GetEnvironmentVariableW,
        IO::{
            CancelIoEx, CreateIoCompletionPort, GetOverlappedResult, GetQueuedCompletionStatus,
            OVERLAPPED,
        },
        JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
            JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_JOB_MEMORY,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
            JOB_OBJECT_LIMIT_PROCESS_TIME, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectAssociateCompletionPortInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject,
        },
        Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
            MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
        },
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
            GetNamedPipeServerProcessId, PIPE_REJECT_REMOTE_CLIENTS,
        },
        SystemInformation::{GetSystemInfo, GetWindowsDirectoryW, SYSTEM_INFO},
        SystemServices::{
            JOB_OBJECT_MSG_END_OF_PROCESS_TIME, JOB_OBJECT_MSG_JOB_MEMORY_LIMIT,
            JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateEventW,
            CreateMutexW, CreateProcessW, CreateTimerQueueTimer, DeleteProcThreadAttributeList,
            DeleteTimerQueueTimer, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetProcessId,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, PROC_THREAD_ATTRIBUTE_JOB_LIST,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, ReleaseMutex,
            ResetEvent, ResumeThread, STARTUPINFOEXW, UpdateProcThreadAttribute,
            WT_EXECUTEONLYONCE, WaitForSingleObject,
        },
    },
};

use super::{RASTER_LIMIT, check_cancel};

pub(super) const UNAVAILABLE: Error = Error::TemporarilyUnavailable;
const WORKER_STARTUP_LIMIT: Duration = Duration::from_secs(10);
const WORKER_WALL_CLOCK_LIMIT: Duration = Duration::from_secs(60);
const WORKER_CPU_LIMIT: Duration = Duration::from_secs(20);

// Windows profile provisioning and restricted process creation have failed under concurrent
// launches. Serialize only this process's setup, never bootstrap, decoding, or timer callbacks.
const LAUNCH_GATE_TIMEOUT_MS: u32 = 10_000;
static LAUNCH_GATE: LazyLock<Option<OwnedHandle>> = LazyLock::new(|| {
    // SAFETY: unnamed, non-inheritable mutex; no security attributes are shared.
    own(unsafe { CreateMutexW(ptr::null(), 0, ptr::null()) }).ok()
});
static LAUNCH_GATE_POISONED: AtomicBool = AtomicBool::new(false);

struct LaunchGuard(&'static OwnedHandle);

impl LaunchGuard {
    fn acquire(cancel: &CancellationToken) -> Result<Self, Error> {
        check_cancel(cancel)?;
        if LAUNCH_GATE_POISONED.load(Ordering::Acquire) {
            return Err(UNAVAILABLE);
        }
        let gate = LAUNCH_GATE.as_ref().ok_or(UNAVAILABLE)?;
        // Cancellation cannot interrupt this Win32 wait; recheck immediately afterwards.
        let result = unsafe { WaitForSingleObject(raw(gate), LAUNCH_GATE_TIMEOUT_MS) };
        if result == WAIT_ABANDONED {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("process.launch_gate_abandoned", "result", 0);
            LAUNCH_GATE_POISONED.store(true, Ordering::Release);
            unsafe { ReleaseMutex(raw(gate)) };
            return Err(UNAVAILABLE);
        }
        if result != WAIT_OBJECT_0 {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            if result == WAIT_TIMEOUT {
                diagnostic("process.launch_gate_timeout", "result", 0);
            } else {
                diagnostic("process.launch_gate_wait", "win32", unsafe {
                    GetLastError()
                });
            }
            check_cancel(cancel)?;
            return Err(UNAVAILABLE);
        }
        let guard = Self(gate);
        if LAUNCH_GATE_POISONED.load(Ordering::Acquire) {
            return Err(UNAVAILABLE);
        }
        check_cancel(cancel)?;
        Ok(guard)
    }
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            LAUNCH_GATE_POISONED.store(true, Ordering::Release);
        }
        if unsafe { ReleaseMutex(raw(self.0)) } == 0 {
            LAUNCH_GATE_POISONED.store(true, Ordering::Release);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct WorkerRuntimeLimits {
    pub(super) startup: Duration,
    pub(super) wall_clock: Duration,
    pub(super) cpu: Duration,
}

impl Default for WorkerRuntimeLimits {
    fn default() -> Self {
        Self {
            startup: WORKER_STARTUP_LIMIT,
            wall_clock: WORKER_WALL_CLOCK_LIMIT,
            cpu: WORKER_CPU_LIMIT,
        }
    }
}

impl WorkerRuntimeLimits {
    fn cpu_limit_100ns(self) -> Result<i64, Error> {
        let ticks = self.cpu.as_nanos() / 100;
        if self.startup.is_zero()
            || self.wall_clock.is_zero()
            || ticks == 0
            || ticks > i64::MAX as u128
        {
            return Err(UNAVAILABLE);
        }
        Ok(ticks as i64)
    }
}
struct TimerContext {
    job: OwnedHandle,
    process: OwnedHandle,
}

struct WallClockTimer {
    timer: usize,
    context: Option<Box<TimerContext>>,
}

impl WallClockTimer {
    fn new(job: &OwnedHandle, process: &OwnedHandle, duration: Duration) -> Result<Self, Error> {
        let due = duration.as_nanos().div_ceil(1_000_000).max(1);
        let due_ms = u32::try_from(due).map_err(|_| UNAVAILABLE)?;
        let context = Box::new(TimerContext {
            job: duplicate(
                job,
                0,
                windows_sys::Win32::Foundation::DUPLICATE_SAME_ACCESS,
            )?,
            process: duplicate(
                process,
                0,
                windows_sys::Win32::Foundation::DUPLICATE_SAME_ACCESS,
            )?,
        });
        let mut timer = ptr::null_mut();
        // SAFETY: the context and both handles outlive any outstanding callback.
        if unsafe {
            CreateTimerQueueTimer(
                &mut timer,
                ptr::null_mut(),
                Some(expire_worker_job),
                (&*context as *const TimerContext).cast_mut().cast(),
                due_ms,
                0,
                WT_EXECUTEONLYONCE,
            )
        } == 0
        {
            return Err(UNAVAILABLE);
        }
        Ok(Self {
            timer: timer as usize,
            context: Some(context),
        })
    }
}

unsafe extern "system" fn expire_worker_job(parameter: *mut core::ffi::c_void, _fired: bool) {
    // SAFETY: timer deletion retains the context until all callbacks complete.
    let context = unsafe { &*parameter.cast::<TimerContext>() };
    if unsafe { TerminateJobObject(raw(&context.job), 2) } == 0 {
        unsafe {
            windows_sys::Win32::System::Threading::TerminateProcess(raw(&context.process), 2)
        };
    }
}

impl Drop for WallClockTimer {
    fn drop(&mut self) {
        if self.timer != 0 {
            // A failed deletion leaves the callback potentially live; retain its context
            // rather than releasing memory or handles that may still be in use.
            let deleted = unsafe {
                DeleteTimerQueueTimer(ptr::null_mut(), self.timer as HANDLE, INVALID_HANDLE_VALUE)
            };
            if deleted == 0 {
                if let Some(context) = self.context.take() {
                    std::mem::forget(context);
                }
            }
            self.timer = 0;
        }
    }
}

#[cfg(any(test, feature = "worker-diagnostics"))]
pub(super) fn diagnostic(stage: &'static str, kind: &'static str, code: u32) {
    eprintln!("[ascii-media-sec005] stage={stage} {kind}=0x{code:08X}");
}
// Diagnostic builds reserve the high byte for a fixed startup stage and the low 24 bits for
// standard Win32 errors; no command-line or user data is encoded in worker exit status.

pub(super) const WORKER_EXIT_STAGE_MASK: u32 = 0xFF00_0000;
pub(super) const WORKER_EXIT_ARGUMENTS: u32 = 0xE100_0000;
pub(super) const WORKER_EXIT_CONNECT_PIPE: u32 = 0xE200_0000;
pub(super) const WORKER_EXIT_SNAPSHOT: u32 = 0xE300_0000;
pub(super) const WORKER_EXIT_SESSION: u32 = 0xE400_0000;
pub(super) const WORKER_EXIT_CONNECT_PEER: u32 = 0xE500_0000;
pub(super) const WORKER_EXIT_CONNECT_INTERNAL: u32 = 0xE600_0000;
pub(super) const WORKER_EXIT_SERVER_PID_QUERY: u32 = 0xE700_0000;
pub(super) const WORKER_EXIT_STATUS_MASK: u32 = 0x00FF_FFFF;

#[cfg(any(test, feature = "worker-diagnostics"))]
fn diagnostic_child_exit(exit_code: u32) {
    let stage_code = exit_code & WORKER_EXIT_STAGE_MASK;
    if stage_code == WORKER_EXIT_SERVER_PID_QUERY {
        diagnostic(
            "worker.startup_peer_pid_query",
            "win32",
            exit_code & WORKER_EXIT_STATUS_MASK,
        );
        return;
    }
    if stage_code == WORKER_EXIT_CONNECT_PIPE {
        diagnostic(
            "worker.startup_connect_pipe",
            "win32",
            exit_code & WORKER_EXIT_STATUS_MASK,
        );
        return;
    }
    let stage = match stage_code {
        WORKER_EXIT_ARGUMENTS => "worker.startup_arguments",
        WORKER_EXIT_SNAPSHOT => "worker.startup_snapshot",
        WORKER_EXIT_SESSION => "worker.startup_session",
        WORKER_EXIT_CONNECT_PEER => "worker.startup_peer_pid_mismatch",
        WORKER_EXIT_CONNECT_INTERNAL => "worker.startup_connect_internal",
        _ => "bootstrap.child_exit",
    };
    diagnostic(stage, "exit_code", exit_code);
}

pub(super) enum PipeConnectFailure {
    Win32(u32),
    ServerPidQuery(u32),
    PeerPidMismatch,
    InvalidHandle,
}
const PIPE_BYTES: u32 = 4096;
/// Two 4 KiB duplex pipe buffers and a page of fixed parent-side control bookkeeping.
pub(super) const CONTROL_BYTES: u64 = PIPE_BYTES as u64 * 3;
/// Application admission floor for a complete OS process, not a measured codec memory estimate.
pub(super) const MIN_WORKER_BYTES: u64 = 8 * 1024 * 1024;
const WORKER_EXE: &str = "ascii-media-video-worker.exe";
const LIBRARIES: [&str; 3] = ["avutil-61.dll", "avcodec-63.dll", "avformat-63.dll"];

// AppContainer profile resolution requires LOCALAPPDATA as well as SystemRoot. Keep only
// those host-required values; never inherit the controller environment.
fn worker_environment() -> Result<Vec<u16>, Error> {
    const LOCAL_APP_DATA_NAME: [u16; 13] = [76, 79, 67, 65, 76, 65, 80, 80, 68, 65, 84, 65, 0];

    let mut local_app_data = [0u16; 260];
    let local_app_data_length = unsafe {
        GetEnvironmentVariableW(
            LOCAL_APP_DATA_NAME.as_ptr(),
            local_app_data.as_mut_ptr(),
            local_app_data.len() as u32,
        )
    };
    if local_app_data_length == 0 {
        #[cfg(any(test, feature = "worker-diagnostics"))]
        diagnostic("process.local_app_data_environment", "win32", unsafe {
            GetLastError()
        });
        return Err(UNAVAILABLE);
    }
    if local_app_data_length >= local_app_data.len() as u32 {
        #[cfg(any(test, feature = "worker-diagnostics"))]
        diagnostic(
            "process.local_app_data_environment",
            "required_length",
            local_app_data_length,
        );
        return Err(UNAVAILABLE);
    }

    let mut windows_directory = [0u16; 260];
    let windows_directory_length = unsafe {
        GetWindowsDirectoryW(
            windows_directory.as_mut_ptr(),
            windows_directory.len() as u32,
        )
    };
    if windows_directory_length == 0 {
        #[cfg(any(test, feature = "worker-diagnostics"))]
        diagnostic("process.get_windows_directory", "win32", unsafe {
            GetLastError()
        });
        return Err(UNAVAILABLE);
    }
    if windows_directory_length >= windows_directory.len() as u32 {
        #[cfg(any(test, feature = "worker-diagnostics"))]
        diagnostic(
            "process.get_windows_directory",
            "required_length",
            windows_directory_length,
        );
        return Err(UNAVAILABLE);
    }

    let capacity = "LOCALAPPDATA="
        .encode_utf16()
        .count()
        .checked_add(local_app_data_length as usize)
        .and_then(|size| size.checked_add(1))
        .and_then(|size| size.checked_add("SystemRoot=".encode_utf16().count()))
        .and_then(|size| size.checked_add(windows_directory_length as usize))
        .and_then(|size| size.checked_add(2))
        .ok_or(Error::SizeOverflow)?;
    let mut environment = Vec::new();
    environment
        .try_reserve_exact(capacity)
        .map_err(|_| Error::AllocationFailed)?;
    environment.extend("LOCALAPPDATA=".encode_utf16());
    environment.extend_from_slice(&local_app_data[..local_app_data_length as usize]);
    environment.push(0);
    environment.extend("SystemRoot=".encode_utf16());
    environment.extend_from_slice(&windows_directory[..windows_directory_length as usize]);
    environment.extend_from_slice(&[0, 0]);
    Ok(environment)
}

pub(super) fn page_bytes(bytes: u64) -> Result<u64, Error> {
    // SAFETY: GetSystemInfo initializes this writable fixed-size structure.
    let page = unsafe {
        let mut info: SYSTEM_INFO = zeroed();
        GetSystemInfo(&mut info);
        u64::from(info.dwPageSize)
    };
    bytes
        .checked_next_multiple_of(page)
        .ok_or(Error::SizeOverflow)
}

struct View {
    pointer: NonNull<u8>,
    len: usize,
}

impl View {
    fn new(mapping: HANDLE, len: usize, access: u32) -> Result<Self, Error> {
        if len == 0 || len > isize::MAX as usize {
            return Err(Error::SizeOverflow);
        }
        // SAFETY: the caller owns an open mapping; the API validates its extent and access.
        let addr = unsafe { MapViewOfFile(mapping, access, 0, 0, len) };
        Ok(Self {
            pointer: NonNull::new(addr.Value.cast()).ok_or(Error::AllocationFailed)?,
            len,
        })
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: the pointer is a unique still-live MapViewOfFile result.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.pointer.as_ptr().cast(),
            })
        };
    }
}

pub(super) struct SnapshotBuilder {
    view: View,
    mapping: OwnedHandle,
}

impl SnapshotBuilder {
    pub(super) fn new(len: usize) -> Result<Self, Error> {
        let bytes = len as u64;
        // SAFETY: no security descriptor or name is borrowed; INVALID_HANDLE_VALUE requests
        // an anonymous, zero-initialized pagefile-backed section (not an on-disk asset path).
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                (bytes >> 32) as u32,
                bytes as u32,
                ptr::null(),
            )
        };
        let mapping = own(handle).map_err(|_| Error::AllocationFailed)?;
        let view = View::new(raw(&mapping), len, FILE_MAP_WRITE)?;
        Ok(Self { view, mapping })
    }

    pub(super) fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: this builder exclusively owns the only view of the fresh read/write mapping.
        unsafe { slice::from_raw_parts_mut(self.view.pointer.as_ptr(), self.view.len) }
    }

    pub(super) fn publish(self) -> Result<Snapshot, Error> {
        let Self { view, mapping } = self;
        let len = view.len;
        drop(view);
        // Keep only a read-only handle and view after publication; no writer is shared.
        let mapping = duplicate(&mapping, FILE_MAP_READ, 0)?;
        Snapshot::map(mapping, len)
    }
}

/// Receives the read-only section duplicated directly into this capped worker.
///
/// Safety: `pipe` is connected to the trusted launcher, which supplies a unique,
/// locally owned handle to an immutable published section.
pub(super) unsafe fn receive_snapshot(mut pipe: &File) -> Result<Snapshot, Error> {
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    let required = JOB_OBJECT_LIMIT_PROCESS_MEMORY
        | JOB_OBJECT_LIMIT_JOB_MEMORY
        | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_PROCESS_TIME;
    // SAFETY: a null job handle queries the caller's associated job, not an arbitrary job.
    if unsafe {
        QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ptr::null_mut(),
        )
    } == 0
        || limits.BasicLimitInformation.LimitFlags & required != required
        || limits.BasicLimitInformation.ActiveProcessLimit != 1
        || limits.BasicLimitInformation.PerProcessUserTimeLimit <= 0
        || limits.ProcessMemoryLimit == 0
        || limits.JobMemoryLimit == 0
    {
        return Err(UNAVAILABLE);
    }
    let mut bootstrap = [0; 16];
    pipe.read_exact(&mut bootstrap).map_err(|_| UNAVAILABLE)?;
    let handle =
        usize::from_le_bytes(bootstrap[..8].try_into().map_err(|_| UNAVAILABLE)?) as HANDLE;
    let len = usize::from_le_bytes(bootstrap[8..].try_into().map_err(|_| UNAVAILABLE)?);
    if len < super::input::FILE_HEADER {
        return Err(UNAVAILABLE);
    }
    // Validate the remotely assigned number through the OS before constructing an owner.
    // The original child-side handle also closes when the capped process is reaped.
    Snapshot::map(duplicate_local(handle, FILE_MAP_READ, 0)?, len)
}

#[cfg(feature = "worker-boundary-probe")]
pub(super) fn receive_probe(mut pipe: &File) -> Result<(OwnedHandle, usize), Error> {
    let mut message = [0; 16];
    pipe.read_exact(&mut message).map_err(|_| UNAVAILABLE)?;
    let event = usize::from_le_bytes(message[..8].try_into().map_err(|_| UNAVAILABLE)?) as HANDLE;
    let cap = usize::from_le_bytes(message[8..].try_into().map_err(|_| UNAVAILABLE)?);
    let event = duplicate_local(
        event,
        windows_sys::Win32::System::Threading::EVENT_MODIFY_STATE,
        0,
    )?;
    Ok((event, cap))
}

pub(super) struct Snapshot {
    view: View,
    mapping: OwnedHandle,
}

impl Snapshot {
    pub(super) fn map(mapping: OwnedHandle, len: usize) -> Result<Self, Error> {
        let view = View::new(raw(&mapping), len, FILE_MAP_READ)?;
        Ok(Self { view, mapping })
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: the view is readable, fully initialized, and the published section has no writers.
        unsafe { slice::from_raw_parts(self.view.pointer.as_ptr(), self.view.len) }
    }
}

pub(super) struct Worker {
    // Keeping the process handle lets us wait until all private allocations are gone.
    job: Option<OwnedHandle>,
    process: OwnedHandle,
    events: OwnedHandle,
    pipe: OwnedHandle,
    io_event: OwnedHandle,
    startup_deadline: Instant,
    wall_clock_deadline: Instant,
    startup_timer: Option<WallClockTimer>,
    wall_timer: Option<WallClockTimer>,
    bootstrapped: bool,
}
#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum CodecProbeMode {
    StallCodec,
    DenyMemory,
    BurnCpu,
    StallStartup,
    StallInit,
}

impl Worker {
    pub(super) fn launch(
        snapshot: &Snapshot,
        memory_limit: usize,
        cancel: &CancellationToken,
    ) -> Result<Self, Error> {
        let exe = std::env::current_exe().map_err(|_| UNAVAILABLE)?;
        let dir = exe.parent().ok_or(UNAVAILABLE)?;
        let worker = dir.join(WORKER_EXE);
        for name in [WORKER_EXE].into_iter().chain(LIBRARIES) {
            let file = std::fs::symlink_metadata(dir.join(name)).map_err(|_| UNAVAILABLE)?;
            if !file.is_file() || file.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(UNAVAILABLE);
            }
        }
        let launch_guard = LaunchGuard::acquire(cancel)?;
        let app_container = AppContainer::create()?;
        let (pipe, nonce) = worker_pipe(&app_container)?;
        let command = format!("{WORKER_EXE} {nonce:032x} {}", std::process::id());
        let mut environment = worker_environment()?;
        let mut worker = Self::spawn(
            &worker,
            pipe,
            memory_limit,
            &command,
            &mut environment,
            &app_container,
            WorkerRuntimeLimits::default(),
        )?;
        drop(launch_guard);
        worker.bootstrap(snapshot, cancel)?;
        Ok(worker)
    }

    #[cfg(all(test, feature = "worker-boundary-probe"))]
    pub(super) fn launch_probe(
        snapshot: &Snapshot,
        memory_limit: usize,
        cancel: &CancellationToken,
        ready: &OwnedHandle,
        mode: CodecProbeMode,
        runtime_limits: WorkerRuntimeLimits,
        observed_process: &mut Option<OwnedHandle>,
    ) -> Result<(Self, OwnedHandle), Error> {
        let exe = std::env::current_exe().map_err(|_| UNAVAILABLE)?;
        let dir = exe.parent().ok_or(UNAVAILABLE)?;
        let worker_exe = dir.join(WORKER_EXE);
        for name in [WORKER_EXE].into_iter().chain(LIBRARIES) {
            let file = std::fs::symlink_metadata(dir.join(name)).map_err(|_| UNAVAILABLE)?;
            if !file.is_file() || file.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(UNAVAILABLE);
            }
        }
        let launch_guard = LaunchGuard::acquire(cancel)?;
        let app_container = AppContainer::create()?;
        let (pipe, nonce) = worker_pipe(&app_container)?;
        let mut worker = Self::spawn_probe(
            &worker_exe,
            pipe,
            nonce,
            memory_limit,
            &app_container,
            mode,
            runtime_limits,
        )?;
        drop(launch_guard);
        *observed_process = Some(duplicate(&worker.process, 0, DUPLICATE_SAME_ACCESS)?);
        worker.bootstrap(snapshot, cancel)?;
        let event = worker.duplicate_into(
            ready,
            windows_sys::Win32::System::Threading::EVENT_MODIFY_STATE,
        )?;
        let mut message = [0; 16];
        message[..8].copy_from_slice(&event.to_le_bytes());
        let cap = match mode {
            CodecProbeMode::DenyMemory => memory_limit as u64,
            CodecProbeMode::BurnCpu => u64::MAX,
            CodecProbeMode::StallCodec
            | CodecProbeMode::StallStartup
            | CodecProbeMode::StallInit => 0,
        };
        message[8..].copy_from_slice(&cap.to_le_bytes());
        worker.request(&message, cancel)?;
        let process = duplicate(&worker.process, 0, DUPLICATE_SAME_ACCESS)?;
        Ok((worker, process))
    }

    #[cfg(all(test, feature = "worker-boundary-probe"))]
    pub(super) fn launch_access_probe(
        snapshot: &Snapshot,
        memory_limit: usize,
        cancel: &CancellationToken,
        path: &Path,
        port: u16,
    ) -> Result<(Self, OwnedHandle, u8), Error> {
        const HEADER: usize = 14;
        if path.as_os_str().len() > PIPE_BYTES as usize {
            return Err(Error::SizeOverflow);
        }
        let wide: Vec<_> = path.as_os_str().encode_wide().collect();
        let payload_len = wide
            .len()
            .checked_mul(2)
            .and_then(|n| n.checked_add(HEADER))
            .ok_or(Error::SizeOverflow)?;
        if !path.is_absolute()
            || port == 0
            || wide.is_empty()
            || wide.contains(&0)
            || payload_len > PIPE_BYTES as usize
        {
            return Err(UNAVAILABLE);
        }
        let exe = std::env::current_exe().map_err(|_| UNAVAILABLE)?;
        let dir = exe.parent().ok_or(UNAVAILABLE)?;
        let worker_exe = dir.join(WORKER_EXE);
        for name in [WORKER_EXE].into_iter().chain(LIBRARIES) {
            let file = std::fs::symlink_metadata(dir.join(name)).map_err(|_| UNAVAILABLE)?;
            if !file.is_file() || file.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(UNAVAILABLE);
            }
        }
        let launch_guard = LaunchGuard::acquire(cancel)?;
        let app_container = AppContainer::create()?;
        let (pipe, nonce) = worker_pipe(&app_container)?;
        let command = format!(
            "{WORKER_EXE} {nonce:032x} {} --boundary-probe",
            std::process::id()
        );
        let mut environment = worker_environment()?;
        let mut worker = Self::spawn(
            &worker_exe,
            pipe,
            memory_limit,
            &command,
            &mut environment,
            &app_container,
            WorkerRuntimeLimits::default(),
        )?;
        drop(launch_guard);
        worker.bootstrap(snapshot, cancel)?;
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(payload_len)
            .map_err(|_| Error::AllocationFailed)?;
        payload.extend_from_slice(&[0; 8]);
        payload.extend_from_slice(&port.to_le_bytes());
        payload.extend_from_slice(&(wide.len() as u32).to_le_bytes());
        for unit in wide {
            payload.extend_from_slice(&unit.to_le_bytes());
        }
        // The leading handle slot is reserved and must remain zero; probe mode needs no
        // controller handle and cannot signal or access the parent through this protocol.
        worker.request(&payload, cancel)?;
        let process = duplicate(&worker.process, 0, DUPLICATE_SAME_ACCESS)?;
        let mut response = [0u8; 24];
        worker.read(&mut response, cancel)?;
        let denied = u32::from_le_bytes(response[..4].try_into().map_err(|_| UNAVAILABLE)?);
        if denied & !0x0f != 0 {
            return Err(UNAVAILABLE);
        }
        for (index, (stage, platform)) in [
            ("boundary_probe.file_read_open", "win32"),
            ("boundary_probe.file_write_open", "win32"),
            ("boundary_probe.loopback_connect", "wsa"),
            ("boundary_probe.child_spawn", "win32"),
        ]
        .into_iter()
        .enumerate()
        {
            let offset = 4 + index * 5;
            let status = response[offset];
            let code = u32::from_le_bytes(
                response[offset + 1..offset + 5]
                    .try_into()
                    .map_err(|_| UNAVAILABLE)?,
            );
            let expected_denied = denied & (1 << index) != 0;
            let os_denial = status == 1 || status == 20;
            if os_denial != expected_denied
                || (status == 0 && code != 0)
                || (status == 1 && index == 3)
                || (status == 1 && platform == "wsa" && code != 10013)
                || (status == 20 && (index != 3 || code != 367))
            {
                return Err(UNAVAILABLE);
            }
            let kind = probe_status_name(status, platform).ok_or(UNAVAILABLE)?;
            diagnostic(stage, kind, code);
        }
        worker.finish_startup()?;
        Ok((worker, process, denied as u8))
    }

    #[cfg(all(test, feature = "worker-boundary-probe"))]
    fn spawn_probe(
        executable: &Path,
        pipe: OwnedHandle,
        nonce: u128,
        memory_limit: usize,
        app_container: &AppContainer,
        mode: CodecProbeMode,
        runtime_limits: WorkerRuntimeLimits,
    ) -> Result<Self, Error> {
        let mode = match mode {
            CodecProbeMode::StallStartup => "--lifecycle-stall-connect",
            CodecProbeMode::StallInit => "--lifecycle-stall-init",
            CodecProbeMode::StallCodec | CodecProbeMode::DenyMemory | CodecProbeMode::BurnCpu => {
                "--lifecycle-probe"
            }
        };
        let command = format!("{WORKER_EXE} {nonce:032x} {} {mode}", std::process::id());
        let mut environment = worker_environment()?;
        Self::spawn(
            executable,
            pipe,
            memory_limit,
            &command,
            &mut environment,
            app_container,
            runtime_limits,
        )
    }

    fn spawn(
        executable: &Path,
        pipe: OwnedHandle,
        memory_limit: usize,
        command: &str,
        environment: &mut [u16],
        app_container: &AppContainer,
        runtime_limits: WorkerRuntimeLimits,
    ) -> Result<Self, Error> {
        let cpu_limit_100ns = runtime_limits.cpu_limit_100ns()?;
        let spawn_started = Instant::now();
        let startup_deadline = spawn_started
            .checked_add(runtime_limits.startup)
            .ok_or(UNAVAILABLE)?;
        let wall_clock_deadline = spawn_started
            .checked_add(runtime_limits.wall_clock)
            .ok_or(UNAVAILABLE)?;
        let dir = executable.parent().ok_or(UNAVAILABLE)?;
        let exe: Vec<_> = executable.as_os_str().encode_wide().chain([0]).collect();
        let cwd: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
        let mut command: Vec<_> = command.encode_utf16().chain([0]).collect();

        // SAFETY: all calls use valid local buffers and OS-owned handles created here. The
        // AppContainer and single-process job are assigned atomically before the worker runs;
        // no controller handles are inherited.
        unsafe {
            let io_event = own_at(
                CreateEventW(ptr::null(), 1, 0, ptr::null()),
                "process.create_io_event",
            )?;
            let job = own_at(
                CreateJobObjectW(ptr::null(), ptr::null()),
                "process.create_job",
            )?;
            let events = own_at(
                CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 1),
                "process.create_completion_port",
            )?;
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY
                | JOB_OBJECT_LIMIT_JOB_MEMORY
                | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_PROCESS_TIME
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            limits.BasicLimitInformation.ActiveProcessLimit = 1;
            limits.BasicLimitInformation.PerProcessUserTimeLimit = cpu_limit_100ns;
            limits.ProcessMemoryLimit = memory_limit;
            limits.JobMemoryLimit = memory_limit;
            let events_info = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
                CompletionKey: ptr::null_mut(),
                CompletionPort: raw(&events),
            };
            if SetInformationJobObject(
                raw(&job),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("process.set_job_limits", "win32", GetLastError());
                return Err(UNAVAILABLE);
            }
            if SetInformationJobObject(
                raw(&job),
                JobObjectAssociateCompletionPortInformation,
                (&raw const events_info).cast(),
                size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32,
            ) == 0
            {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("process.associate_completion_port", "win32", GetLastError());
                return Err(UNAVAILABLE);
            }
            let mut jobs = [raw(&job)];
            let mut security = app_container.capabilities();
            // PROCESS_CREATION_CHILD_PROCESS_RESTRICTED from winbase.h. Keep the Job
            // active-process limit too: the independent kernel limit is defense in depth.
            let mut child_policy = 1u32;
            let mut attrs = Attributes::new(3)?;
            attrs.set(
                "process.attribute_job_list",
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                &mut jobs,
            )?;
            attrs.set(
                "process.attribute_security_capabilities",
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                &mut security,
            )?;
            attrs.set(
                "process.attribute_child_policy",
                PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY as usize,
                &mut child_policy,
            )?;
            let mut startup: STARTUPINFOEXW = zeroed();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.lpAttributeList = attrs.list();
            let mut process: PROCESS_INFORMATION = zeroed();
            if CreateProcessW(
                exe.as_ptr(),
                command.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_NO_WINDOW
                    | CREATE_SUSPENDED
                    | EXTENDED_STARTUPINFO_PRESENT
                    | CREATE_UNICODE_ENVIRONMENT,
                environment.as_mut_ptr().cast(),
                cwd.as_ptr(),
                &startup.StartupInfo,
                &mut process,
            ) == 0
            {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("process.create_restricted_worker", "win32", GetLastError());
                return Err(UNAVAILABLE);
            }
            // No untrusted code runs until both timers are armed.
            let process_handle = OwnedHandle::from_raw_handle(process.hProcess);
            let thread_handle = OwnedHandle::from_raw_handle(process.hThread);
            let setup = (|| {
                let now = Instant::now();
                if now >= startup_deadline || now >= wall_clock_deadline {
                    return Err(UNAVAILABLE);
                }
                let wall_timer = WallClockTimer::new(
                    &job,
                    &process_handle,
                    wall_clock_deadline.saturating_duration_since(now),
                )?;
                let startup_timer = WallClockTimer::new(
                    &job,
                    &process_handle,
                    startup_deadline.saturating_duration_since(Instant::now()),
                )?;
                if ResumeThread(raw(&thread_handle)) == u32::MAX {
                    return Err(UNAVAILABLE);
                }
                Ok((wall_timer, startup_timer))
            })();
            let (wall_timer, startup_timer) = match setup {
                Ok(timers) => timers,
                Err(error) => {
                    if TerminateJobObject(raw(&job), 1) == 0 {
                        windows_sys::Win32::System::Threading::TerminateProcess(
                            raw(&process_handle),
                            1,
                        );
                    }
                    WaitForSingleObject(raw(&process_handle), u32::MAX);
                    return Err(error);
                }
            };
            Ok(Self {
                job: Some(job),
                process: process_handle,
                events,
                pipe,
                io_event,
                startup_deadline,
                wall_clock_deadline,
                wall_timer: Some(wall_timer),
                startup_timer: Some(startup_timer),
                bootstrapped: false,
            })
        }
    }

    fn bootstrap(&mut self, snapshot: &Snapshot, cancel: &CancellationToken) -> Result<(), Error> {
        let pipe = raw(&self.pipe);
        self.transfer(true, cancel, |overlapped| {
            // SAFETY: `pipe` is our overlapped server, and transfer keeps OVERLAPPED alive.
            unsafe { ConnectNamedPipe(pipe, overlapped) }
        })?;
        let mut client = 0;
        // SAFETY: the connected server and retained process handle stay valid throughout.
        unsafe {
            if GetNamedPipeClientProcessId(pipe, &mut client) == 0 {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("bootstrap.client_pid_query", "win32", GetLastError());
                return Err(UNAVAILABLE);
            }
            if client == 0 || client != GetProcessId(raw(&self.process)) {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("bootstrap.client_pid_mismatch", "result", 0);
                return Err(Error::PermissionDenied);
            }
        }
        check_cancel(cancel)?;
        // Duplicate to the retained process handle, never to a process reopened by PID.
        let handle = self.duplicate_into(&snapshot.mapping, FILE_MAP_READ)?;
        let mut message = [0; 16];
        message[..8].copy_from_slice(&handle.to_le_bytes());
        message[8..].copy_from_slice(&snapshot.view.len.to_le_bytes());
        self.request(&message, cancel)?;
        Ok(())
    }

    pub(super) fn finish_startup(&mut self) -> Result<(), Error> {
        if let Some(error) = self.deadline_error() {
            return Err(error);
        }
        self.startup_timer.take();
        if let Some(error) = self.deadline_error() {
            return Err(error);
        }
        self.bootstrapped = true;
        Ok(())
    }

    fn duplicate_into(&self, source: &OwnedHandle, access: u32) -> Result<usize, Error> {
        let mut target = ptr::null_mut();
        // SAFETY: both handles are owned and live. The non-inheritable duplicate belongs
        // exclusively to the already capped child, including on later bootstrap failure.
        let duplicated = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                raw(source),
                raw(&self.process),
                &mut target,
                access,
                0,
                0,
            )
        };
        if duplicated == 0 {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("bootstrap.duplicate_snapshot", "win32", unsafe {
                GetLastError()
            });
            return Err(self.failure());
        }
        Ok(target as usize)
    }

    pub(super) fn request(
        &mut self,
        mut request: &[u8],
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let pipe = raw(&self.pipe);
        debug_assert!(request.len() <= PIPE_BYTES as usize);
        while !request.is_empty() {
            let sent = self.transfer(false, cancel, |overlapped| {
                // SAFETY: transfer drains the operation before this borrowed slice is released.
                unsafe {
                    WriteFile(
                        pipe,
                        request.as_ptr(),
                        request.len() as u32,
                        ptr::null_mut(),
                        overlapped,
                    )
                }
            })?;
            if sent == 0 {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("pipe.write_zero_bytes", "result", 0);
                return Err(self.failure());
            }
            request = &request[sent..];
        }
        check_cancel(cancel)
    }

    pub(super) fn read(
        &mut self,
        mut output: &mut [u8],
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let pipe = raw(&self.pipe);
        while !output.is_empty() {
            let requested = output.len().min(PIPE_BYTES as usize) as u32;
            let received = self.transfer(false, cancel, |overlapped| {
                // SAFETY: the output region stays exclusively borrowed through completion.
                unsafe {
                    ReadFile(
                        pipe,
                        output.as_mut_ptr(),
                        requested,
                        ptr::null_mut(),
                        overlapped,
                    )
                }
            })?;
            if received == 0 {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("pipe.read_zero_bytes", "result", 0);
                return Err(self.failure());
            }
            output = &mut output[received..];
        }
        check_cancel(cancel)
    }

    fn deadline_error(&self) -> Option<Error> {
        let now = Instant::now();
        if !self.bootstrapped && now >= self.startup_deadline {
            Some(Error::BudgetExceeded(
                ascii_core::BudgetKind::WorkerStartupTime,
            ))
        } else if now >= self.wall_clock_deadline {
            Some(Error::BudgetExceeded(
                ascii_core::BudgetKind::WorkerWallClockTime,
            ))
        } else {
            None
        }
    }
    // One operation at a time owns the event and its borrowed I/O buffer.
    fn transfer(
        &mut self,
        connecting: bool,
        cancel: &CancellationToken,
        start: impl FnOnce(*mut OVERLAPPED) -> i32,
    ) -> Result<usize, Error> {
        check_cancel(cancel)?;
        if let Some(error) = self.deadline_error() {
            self.terminate();
            return Err(error);
        }
        // SAFETY: the OVERLAPPED, event and the caller's slice stay live and immobile until
        // completion, including on the cancellation and wait-error paths below.
        unsafe {
            let pipe = raw(&self.pipe);
            let mut overlapped: OVERLAPPED = zeroed();
            overlapped.hEvent = raw(&self.io_event);
            if ResetEvent(overlapped.hEvent) == 0 {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("pipe.reset_event", "win32", GetLastError());
                return Err(UNAVAILABLE);
            }
            if start(&mut overlapped) == 0 {
                let status = GetLastError();
                if connecting && status == ERROR_PIPE_CONNECTED {
                    if let Some(error) = self.deadline_error() {
                        self.terminate();
                        return Err(error);
                    }
                    check_cancel(cancel)?;
                    return Ok(0);
                }
                if status != ERROR_IO_PENDING {
                    #[cfg(any(test, feature = "worker-diagnostics"))]
                    diagnostic(
                        if connecting {
                            "bootstrap.connect_start"
                        } else {
                            "pipe.io_start"
                        },
                        "win32",
                        status,
                    );
                    return Err(self.failure());
                }
            }
            loop {
                let wait = WaitForSingleObject(overlapped.hEvent, 5);
                let deadline_error = self.deadline_error();
                if wait == WAIT_OBJECT_0 && deadline_error.is_none() {
                    break;
                }
                #[cfg(any(test, feature = "worker-diagnostics"))]
                let wait_error = if wait != WAIT_OBJECT_0 && wait != WAIT_TIMEOUT {
                    Some(GetLastError())
                } else {
                    None
                };
                let process_wait = if connecting {
                    WaitForSingleObject(raw(&self.process), 0)
                } else {
                    WAIT_TIMEOUT
                };
                #[cfg(any(test, feature = "worker-diagnostics"))]
                let process_wait_error = if connecting
                    && process_wait != WAIT_OBJECT_0
                    && process_wait != WAIT_TIMEOUT
                {
                    Some(GetLastError())
                } else {
                    None
                };
                if deadline_error.is_some()
                    || wait != WAIT_TIMEOUT
                    || cancel.is_cancelled()
                    || process_wait != WAIT_TIMEOUT
                {
                    #[cfg(any(test, feature = "worker-diagnostics"))]
                    {
                        if let Some(code) = wait_error {
                            diagnostic("pipe.overlapped_wait", "win32", code);
                        }
                        if let Some(code) = process_wait_error {
                            diagnostic("bootstrap.process_wait", "win32", code);
                        }
                        if connecting && process_wait == WAIT_OBJECT_0 {
                            let mut exit_code = 0;
                            if GetExitCodeProcess(raw(&self.process), &mut exit_code) != 0 {
                                diagnostic_child_exit(exit_code);
                            } else {
                                diagnostic("bootstrap.child_exit_query", "win32", GetLastError());
                            }
                        }
                    }
                    CancelIoEx(pipe, &overlapped);
                    self.terminate();
                    let mut discarded = 0;
                    // A cancel request alone does not release the OVERLAPPED or buffer.
                    // Closing the job shuts down the worker; cancel also handles a
                    // connection that has not yet acquired a peer.
                    GetOverlappedResult(pipe, &overlapped, &mut discarded, 1);
                    check_cancel(cancel)?;
                    if let Some(error) = deadline_error {
                        return Err(error);
                    }
                    return Err(self.failure());
                }
            }
            let mut count = 0;
            if GetOverlappedResult(pipe, &overlapped, &mut count, 0) == 0 {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("pipe.complete_io", "win32", GetLastError());
                return Err(self.failure());
            }
            check_cancel(cancel)?;
            if let Some(error) = self.deadline_error() {
                self.terminate();
                return Err(error);
            }
            Ok(count as usize)
        }
    }

    fn terminate(&mut self) {
        // Stop/join the one-shot timer callback before closing the job handle it references.
        self.startup_timer.take();
        self.wall_timer.take();
        if let Some(job) = self.job.take() {
            // SAFETY: both handles were obtained on atomic job launch. No child or other
            // owner holds a copy of the job handle. Kill-on-close precedes any reap wait.
            unsafe {
                if TerminateJobObject(raw(&job), 1) == 0 {
                    windows_sys::Win32::System::Threading::TerminateProcess(raw(&self.process), 1);
                }
            }
            drop(job);
        }
    }

    pub(super) fn failure(&self) -> Error {
        if let Some(error) = self.deadline_error() {
            return error;
        }
        #[cfg(any(test, feature = "worker-diagnostics"))]
        if unsafe { WaitForSingleObject(raw(&self.process), 0) } == WAIT_OBJECT_0 {
            let mut exit_code = 0;
            if unsafe { GetExitCodeProcess(raw(&self.process), &mut exit_code) } != 0 {
                diagnostic_child_exit(exit_code);
            } else {
                diagnostic("worker.failure_exit_query", "win32", unsafe {
                    GetLastError()
                });
            }
        }
        // Hard-limit completion packets are positive evidence only. Windows does not guarantee
        // delivery, so an unobserved hit or other runtime failure is not labeled budget denial.
        for _ in 0..16 {
            let (mut code, mut key, mut data) = (0, 0, ptr::null_mut());
            // SAFETY: output slots are valid and zero timeout prevents blocking.
            if unsafe {
                GetQueuedCompletionStatus(raw(&self.events), &mut code, &mut key, &mut data, 0)
            } == 0
            {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("worker.failure_completion_port", "win32", unsafe {
                    GetLastError()
                });
                break;
            }
            if matches!(
                code,
                JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT | JOB_OBJECT_MSG_JOB_MEMORY_LIMIT
            ) {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("worker.job_memory_limit", "job_message", code);
                return RASTER_LIMIT;
            }
            if code == JOB_OBJECT_MSG_END_OF_PROCESS_TIME {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("worker.job_cpu_time_limit", "job_message", code);
                return Error::BudgetExceeded(ascii_core::BudgetKind::WorkerCpuTime);
            }
        }
        UNAVAILABLE
    }
}

fn probe_status_name(status: u8, platform: &str) -> Option<&'static str> {
    Some(match (status, platform) {
        (0, _) => "result",
        (1, "wsa") => "wsa_permission_denied",
        (1, _) => "win32_permission_denied",
        (2, "wsa") => "wsa_timed_out",
        (2, _) => "win32_timed_out",
        (3, "wsa") => "wsa_would_block",
        (3, _) => "win32_would_block",
        (4, "wsa") => "wsa_not_found",
        (4, _) => "win32_not_found",
        (5, "wsa") => "wsa_connection_refused",
        (5, _) => "win32_connection_refused",
        (6, "wsa") => "wsa_connection_reset",
        (6, _) => "win32_connection_reset",
        (7, "wsa") => "wsa_connection_aborted",
        (7, _) => "win32_connection_aborted",
        (8, "wsa") => "wsa_not_connected",
        (8, _) => "win32_not_connected",
        (9, "wsa") => "wsa_addr_in_use",
        (9, _) => "win32_addr_in_use",
        (10, "wsa") => "wsa_addr_not_available",
        (10, _) => "win32_addr_not_available",
        (11, "wsa") => "wsa_broken_pipe",
        (11, _) => "win32_broken_pipe",
        (12, "wsa") => "wsa_already_exists",
        (12, _) => "win32_already_exists",
        (13, "wsa") => "wsa_invalid_input",
        (13, _) => "win32_invalid_input",
        (14, "wsa") => "wsa_invalid_data",
        (14, _) => "win32_invalid_data",
        (15, "wsa") => "wsa_write_zero",
        (15, _) => "win32_write_zero",
        (16, "wsa") => "wsa_interrupted",
        (16, _) => "win32_interrupted",
        (17, "wsa") => "wsa_unexpected_eof",
        (17, _) => "win32_unexpected_eof",
        (18, "wsa") => "wsa_out_of_memory",
        (18, _) => "win32_out_of_memory",
        (19, "wsa") => "wsa_other_error",
        (19, _) => "win32_other_error",
        (20, "win32") => "win32_child_process_blocked",
        (21, "wsa") => "wsa_connect_pending_timeout",
        (22, "wsa") => "wsa_connect_in_progress",
        (23, "wsa") => "wsa_connect_already",
        (24, "wsa") => "wsa_startup_failed",
        (25, "wsa") => "wsa_socket_failed",
        (26, "wsa") => "wsa_nonblocking_failed",
        (27, "wsa") => "wsa_select_failed",
        (28, "wsa") => "wsa_so_error_query_failed",
        _ => return None,
    })
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.terminate();
        // SAFETY: the retained process handle remains valid after job termination. Keep
        // the worker's ledger permits alive until its private allocations are gone.
        unsafe { WaitForSingleObject(raw(&self.process), u32::MAX) };
    }
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new(count: u32) -> Result<Self, Error> {
        let mut bytes = 0usize;
        // SAFETY: a null list queries the exact storage required by the opaque OS structure.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), count, 0, &mut bytes) };
        if bytes == 0 {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("process.attribute_list_size", "win32", unsafe {
                GetLastError()
            });
            return Err(UNAVAILABLE);
        }
        let words = bytes.div_ceil(size_of::<usize>());
        let mut storage = Vec::new();
        storage
            .try_reserve_exact(words)
            .map_err(|_| Error::AllocationFailed)?;
        storage.resize(words, 0);
        // SAFETY: the backing is sufficiently aligned, zeroed, and sized for the list.
        if unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), count, 0, &mut bytes)
        } == 0
        {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("process.initialize_attribute_list", "win32", unsafe {
                GetLastError()
            });
            return Err(UNAVAILABLE);
        }
        Ok(Self(storage))
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    // The caller declares values before the attribute list and keeps them alive until deletion.
    unsafe fn set<T>(
        &mut self,
        stage: &'static str,
        attribute: usize,
        value: &mut T,
    ) -> Result<(), Error> {
        #[cfg(not(any(test, feature = "worker-diagnostics")))]
        let _ = stage;
        // SAFETY: the list is initialized; `value` supplies the exact fixed-size attribute.
        if unsafe {
            UpdateProcThreadAttribute(
                self.list(),
                0,
                attribute,
                (value as *mut T).cast(),
                size_of::<T>(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } == 0
        {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic(stage, "win32", unsafe { GetLastError() });
            return Err(UNAVAILABLE);
        }
        Ok(())
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: successful initialization transfers exactly one deletion obligation.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

fn worker_pipe(app_container: &AppContainer) -> Result<(OwnedHandle, u128), Error> {
    let mut nonce = [0u8; 16];
    // SAFETY: this is a stack buffer of the exact advertised size.
    let random_status = unsafe {
        BCryptGenRandom(
            ptr::null_mut(),
            nonce.as_mut_ptr(),
            nonce.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if random_status < 0 {
        #[cfg(any(test, feature = "worker-diagnostics"))]
        diagnostic("pipe.random_nonce", "ntstatus", random_status as u32);
        return Err(UNAVAILABLE);
    }
    let nonce = u128::from_le_bytes(nonce);
    let wide = pipe_name(nonce);
    let mut security = app_container.pipe_security()?;
    let attributes = security.attributes();
    // The host-namespace broker's DACL allows the current logon SID and exact package SID;
    // these allow ACEs are a union, so a same-logon peer can connect. Bootstrap rejects a
    // mismatched client PID before sending data, but a peer can still consume this instance
    // and deny startup. Remote pipe clients are rejected.
    // SAFETY: the pipe name and security descriptor remain live through creation; the handle
    // is non-inheritable and this process keeps the only server-side copy.
    let pipe = own_at(
        unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BYTES,
                PIPE_BYTES,
                0,
                &attributes,
            )
        },
        "pipe.create_server",
    )?;
    Ok((pipe, nonce))
}

// This broker is full-trust while the client is an AppContainer. The `LOCAL\` form can be
// translated to the client's package namespace and was observed as ERROR_FILE_NOT_FOUND;
// use the host pipe namespace and constrain it with the package/logon SIDs and peer-PID check.
fn pipe_name(nonce: u128) -> Vec<u16> {
    format!(r"\\.\pipe\asciiwall-video-{nonce:032x}")
        .encode_utf16()
        .chain([0])
        .collect()
}

pub(super) fn connect_to_parent(nonce: u128, expected_parent: u32) -> Result<File, Error> {
    match connect_to_parent_with_status(nonce, expected_parent) {
        Ok(pipe) => Ok(pipe),
        Err(PipeConnectFailure::Win32(code)) => {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.client_open", "win32", code);
            Err(UNAVAILABLE)
        }
        Err(PipeConnectFailure::ServerPidQuery(code)) => {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("bootstrap.server_pid_query", "win32", code);
            Err(UNAVAILABLE)
        }
        Err(PipeConnectFailure::PeerPidMismatch) => {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("bootstrap.server_pid_mismatch", "result", 0);
            Err(Error::PermissionDenied)
        }
        Err(PipeConnectFailure::InvalidHandle) => {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.client_open", "result", 0);
            Err(UNAVAILABLE)
        }
    }
}

pub(super) fn connect_to_parent_with_status(
    nonce: u128,
    expected_parent: u32,
) -> Result<File, PipeConnectFailure> {
    let wide = pipe_name(nonce);
    // SAFETY: this name is constructed locally from a nonce, never supplied as a path.
    // The server is not allowed to impersonate this client, even before verification.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            ptr::null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            ptr::null_mut(),
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(PipeConnectFailure::Win32(unsafe { GetLastError() }));
    }
    let pipe = own(handle).map_err(|_| PipeConnectFailure::InvalidHandle)?;
    let mut actual_parent = 0;
    // SAFETY: pipe is the worker's live, non-inheritable client handle.
    if unsafe { GetNamedPipeServerProcessId(raw(&pipe), &mut actual_parent) } == 0 {
        return Err(PipeConnectFailure::ServerPidQuery(unsafe {
            GetLastError()
        }));
    }
    if actual_parent == 0 || actual_parent != expected_parent {
        return Err(PipeConnectFailure::PeerPidMismatch);
    }
    Ok(pipe.into())
}

fn duplicate(source: &OwnedHandle, access: u32, options: u32) -> Result<OwnedHandle, Error> {
    duplicate_local(raw(source), access, options)
}

fn duplicate_local(source: HANDLE, access: u32, options: u32) -> Result<OwnedHandle, Error> {
    let mut duplicate = ptr::null_mut();
    // SAFETY: the OS validates the source. Only this code owns the returned duplicate.
    unsafe {
        let this_process = GetCurrentProcess();
        if DuplicateHandle(
            this_process,
            source,
            this_process,
            &mut duplicate,
            access,
            0,
            options,
        ) == 0
        {
            return Err(UNAVAILABLE);
        }
    }
    own(duplicate)
}

fn own(handle: HANDLE) -> Result<OwnedHandle, Error> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(UNAVAILABLE);
    }
    // SAFETY: all callers pass newly created handles whose ownership is transferred here.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn own_at(handle: HANDLE, stage: &'static str) -> Result<OwnedHandle, Error> {
    #[cfg(not(any(test, feature = "worker-diagnostics")))]
    let _ = stage;
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        #[cfg(any(test, feature = "worker-diagnostics"))]
        diagnostic(stage, "win32", unsafe { GetLastError() });
        return Err(UNAVAILABLE);
    }
    // SAFETY: the caller transfers a newly created handle after validating the API result.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle()
}

#[cfg(test)]
mod tests {
    use std::{thread, time::Duration};

    use windows_sys::Win32::{
        Foundation::CompareObjectHandles,
        Security::SECURITY_ATTRIBUTES,
        System::Threading::{CREATE_SUSPENDED, STARTUPINFOW, TerminateProcess},
    };

    use super::*;

    const CAP: usize = 32 * 1024 * 1024;
    const EARLY_EXIT: &str = "ascii-media-video-worker.exe --worker-test-early-exit";

    fn bootstrap(worker: &mut Worker, snapshot: &Snapshot) -> Result<(), Error> {
        let token = CancellationToken::new();
        let (done, finished) = std::sync::mpsc::channel::<()>();
        thread::scope(|scope| {
            let cancel = &token;
            scope.spawn(move || {
                if finished.recv_timeout(Duration::from_secs(10)).is_err() {
                    cancel.cancel();
                }
            });
            let result = worker.bootstrap(snapshot, &token);
            let _ = done.send(());
            result
        })
    }

    fn snapshot() -> Snapshot {
        SnapshotBuilder::new(super::super::input::FILE_HEADER)
            .unwrap()
            .publish()
            .unwrap()
    }

    #[test]
    #[ignore = "requires an AppContainer-readable test executable; run explicitly on a staged Windows host"]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_worker_bootstrap_never_inherits_through_concurrent_launch() {
        let exe = std::env::current_exe().unwrap();
        let worker_exe = exe.parent().unwrap().join(WORKER_EXE);
        let snapshot = snapshot();
        let app_container = AppContainer::create().unwrap();
        let (pipe, nonce) = worker_pipe(&app_container).unwrap();
        let mut worker = Worker::spawn_probe(
            &worker_exe,
            pipe,
            nonce,
            CAP,
            &app_container,
            CodecProbeMode::StallCodec,
            WorkerRuntimeLimits::default(),
        )
        .unwrap();
        let observer = BroadInheritanceChild::spawn(&exe);
        assert!(
            observer.inherited(&observer.sentinel),
            "test child did not inherit the positive control"
        );
        assert!(!observer.inherited(&snapshot.mapping));
        assert!(!observer.inherited(&worker.pipe));
        assert!(!observer.inherited(worker.job.as_ref().unwrap()));
        assert!(!observer.inherited(&worker.io_event));
        assert_eq!(bootstrap(&mut worker, &snapshot), Ok(()));
        let process = duplicate(&worker.process, 0, DUPLICATE_SAME_ACCESS).unwrap();
        drop(worker);
        // SAFETY: the process handle is a retained duplicate of the test's own worker.
        assert_eq!(
            unsafe { WaitForSingleObject(raw(&process), 0) },
            WAIT_OBJECT_0
        );
    }
    #[test]
    #[ignore = "Windows native AppContainer pipe peer-authentication probe; run on a supported host"]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_worker_pipe_rejects_same_logon_peer_before_bootstrap_data() {
        let exe = std::env::current_exe().unwrap();
        let worker_exe = exe.parent().unwrap().join(WORKER_EXE);
        let app_container = AppContainer::create().unwrap();
        let (pipe, nonce) = worker_pipe(&app_container).unwrap();
        let mut worker = Worker::spawn_probe(
            &worker_exe,
            pipe,
            nonce,
            CAP,
            &app_container,
            CodecProbeMode::StallStartup,
            WorkerRuntimeLimits::default(),
        )
        .unwrap();
        let client = connect_to_parent(nonce, std::process::id()).unwrap();
        // The first same-logon client occupies the sole instance even though bootstrap
        // will reject its PID. A second client cannot reach the worker's server.
        assert!(matches!(
            connect_to_parent_with_status(nonce, std::process::id()),
            Err(PipeConnectFailure::Win32(
                windows_sys::Win32::Foundation::ERROR_PIPE_BUSY
            ))
        ));
        assert_eq!(
            bootstrap(&mut worker, &snapshot()),
            Err(Error::PermissionDenied)
        );
        let mut available = 1;
        // SAFETY: the connected client handle is owned by this test and the output slot is valid.
        assert_ne!(
            unsafe {
                windows_sys::Win32::System::Pipes::PeekNamedPipe(
                    client.as_raw_handle(),
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    &mut available,
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!(available, 0, "the untrusted peer received bootstrap bytes");
    }
    #[test]
    #[ignore = "requires an AppContainer-readable test executable; run explicitly on a staged Windows host"]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_worker_bootstrap_reports_early_exit() {
        let exe = std::env::current_exe().unwrap();
        let worker_exe = exe.parent().unwrap().join(WORKER_EXE);
        let app_container = AppContainer::create().unwrap();
        let (pipe, _) = worker_pipe(&app_container).unwrap();
        let mut environment = worker_environment().unwrap();
        let mut worker = Worker::spawn(
            &worker_exe,
            pipe,
            CAP,
            EARLY_EXIT,
            &mut environment,
            &app_container,
            WorkerRuntimeLimits::default(),
        )
        .unwrap();
        assert_eq!(bootstrap(&mut worker, &snapshot()), Err(UNAVAILABLE));
        // SAFETY: the retained handle belongs to the test's own self-exiting worker.
        assert_eq!(
            unsafe { WaitForSingleObject(raw(&worker.process), 0) },
            WAIT_OBJECT_0
        );
    }

    struct BroadInheritanceChild {
        process: OwnedHandle,
        sentinel: OwnedHandle,
    }

    impl BroadInheritanceChild {
        fn spawn(exe: &Path) -> Self {
            let exe: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
            let mut environment = worker_environment().unwrap();
            // SAFETY: all buffers are local. The separate process is the exact test executable
            // and is never resumed. The kernel applies handle inheritance when creating it.
            unsafe {
                let attributes = SECURITY_ATTRIBUTES {
                    nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: ptr::null_mut(),
                    bInheritHandle: 1,
                };
                let sentinel = own(CreateEventW(&attributes, 1, 0, ptr::null())).unwrap();
                let mut startup: STARTUPINFOW = zeroed();
                startup.cb = size_of::<STARTUPINFOW>() as u32;
                let mut info: PROCESS_INFORMATION = zeroed();
                assert_ne!(
                    CreateProcessW(
                        exe.as_ptr(),
                        ptr::null_mut(),
                        ptr::null(),
                        ptr::null(),
                        1,
                        CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                        environment.as_mut_ptr().cast(),
                        ptr::null(),
                        &startup,
                        &mut info
                    ),
                    0
                );
                let process = OwnedHandle::from_raw_handle(info.hProcess);
                drop(OwnedHandle::from_raw_handle(info.hThread));
                Self { process, sentinel }
            }
        }

        fn inherited(&self, original: &OwnedHandle) -> bool {
            let mut inherited = ptr::null_mut();
            // SAFETY: use the original handle number only in our own suspended test child.
            // Compare the duplicated object's kernel identity, not just its numeric value.
            unsafe {
                if DuplicateHandle(
                    raw(&self.process),
                    raw(original),
                    GetCurrentProcess(),
                    &mut inherited,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                ) == 0
                {
                    return false;
                }
                let inherited = own(inherited).unwrap();
                CompareObjectHandles(raw(original), raw(&inherited)) != 0
            }
        }
    }

    impl Drop for BroadInheritanceChild {
        fn drop(&mut self) {
            // SAFETY: only the test-owned, never-resumed child is terminated and reaped.
            unsafe {
                TerminateProcess(raw(&self.process), 1);
                WaitForSingleObject(raw(&self.process), u32::MAX);
            }
        }
    }
}
