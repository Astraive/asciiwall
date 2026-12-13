use std::{
    fmt::Write as _,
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

use super::{
    channel::{BOOTSTRAP_BYTES, Channel, MAILBOX_BYTES, Reservations},
    lifecycle::{Leases, Reaper, WallClockTimer, terminate},
    windows_sandbox::{AppContainer, ObjectSecurity},
};
use ascii_core::{CancellationToken, Error};
#[cfg(all(test, feature = "worker-boundary-probe"))]
use windows_sys::Win32::Foundation::DUPLICATE_SAME_ACCESS;
#[cfg(any(test, feature = "worker-diagnostics"))]
use windows_sys::Win32::{Foundation::GetLastError, System::Threading::GetExitCodeProcess};
use windows_sys::Win32::{
    Foundation::{
        DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::{
        Environment::GetEnvironmentVariableW,
        IO::{CreateIoCompletionPort, GetQueuedCompletionStatus},
        JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
            JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_JOB_MEMORY,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
            JOB_OBJECT_LIMIT_PROCESS_TIME, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectAssociateCompletionPortInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        },
        Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
            MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
        },
        SystemInformation::{GetSystemInfo, GetWindowsDirectoryW, SYSTEM_INFO},
        SystemServices::{
            JOB_OBJECT_MSG_END_OF_PROCESS_TIME, JOB_OBJECT_MSG_JOB_MEMORY_LIMIT,
            JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateMutexW,
            CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
            GetCurrentProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, PROC_THREAD_ATTRIBUTE_JOB_LIST,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, ReleaseMutex,
            ResumeThread, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForMultipleObjects,
            WaitForSingleObject,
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

#[cfg(any(test, feature = "worker-diagnostics"))]
pub(super) fn diagnostic(stage: &'static str, kind: &'static str, code: u32) {
    eprintln!("[ascii-media-sec005] stage={stage} {kind}=0x{code:08X}");
}
// Exit codes report only fixed startup stages, never command-line or user data.

pub(super) const WORKER_EXIT_ARGUMENTS: u32 = 0xE100_0000;
pub(super) const WORKER_EXIT_CHANNEL: u32 = 0xE200_0000;
pub(super) const WORKER_EXIT_SNAPSHOT: u32 = 0xE300_0000;
pub(super) const WORKER_EXIT_SESSION: u32 = 0xE400_0000;

#[cfg(any(test, feature = "worker-diagnostics"))]
fn diagnostic_child_exit(exit_code: u32) {
    const WORKER_EXIT_STAGE_MASK: u32 = 0xFF00_0000;
    let stage_code = exit_code & WORKER_EXIT_STAGE_MASK;
    let stage = match stage_code {
        WORKER_EXIT_ARGUMENTS => "worker.startup_arguments",
        WORKER_EXIT_SNAPSHOT => "worker.startup_snapshot",
        WORKER_EXIT_SESSION => "worker.startup_session",
        WORKER_EXIT_CHANNEL => "worker.startup_private_channel",
        _ => "bootstrap.child_exit",
    };
    diagnostic(stage, "exit_code", exit_code);
}

/// Two shared mailboxes, the receive cache, the child bootstrap page and control bookkeeping.
pub(super) const CONTROL_BYTES: u64 = MAILBOX_BYTES as u64 * 5;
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

pub(super) struct View {
    pub(super) pointer: NonNull<u8>,
    len: usize,
}

// SAFETY: the view belongs to the process address space, not to the mapping thread.
// Moving the sole owner also moves the unmapping obligation; existing borrows prevent
// moving it out from under local access. This does not permit sharing a View by reference.
unsafe impl Send for View {}

impl View {
    pub(super) fn new(mapping: HANDLE, len: usize, access: u32) -> Result<Self, Error> {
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
        let security = ObjectSecurity::new()?;
        // SAFETY: INVALID_HANDLE_VALUE requests an anonymous, pagefile-backed section,
        // not an on-disk asset path. The security descriptor is copied during creation.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                &security.attributes(),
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

pub(super) fn validate_worker_job() -> Result<(), Error> {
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
    Ok(())
}

/// Receives the read-only section duplicated directly into this capped worker.
///
/// Safety: this channel belongs to the trusted launcher, which supplies a unique,
/// locally owned handle to an immutable published section.
pub(super) unsafe fn receive_snapshot(mut channel: impl Read) -> Result<Snapshot, Error> {
    let mut bootstrap = [0; 16];
    channel
        .read_exact(&mut bootstrap)
        .map_err(|_| UNAVAILABLE)?;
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
pub(super) fn receive_probe(mut channel: impl Read) -> Result<(OwnedHandle, usize), Error> {
    let mut message = [0; 16];
    channel.read_exact(&mut message).map_err(|_| UNAVAILABLE)?;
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
    job: Option<OwnedHandle>,
    events: OwnedHandle,
    channel: Channel,
    challenge: u128,
    startup_deadline: Instant,
    wall_clock_deadline: Instant,
    startup_timer: Option<WallClockTimer>,
    wall_timer: Option<WallClockTimer>,
    bootstrapped: bool,
    #[cfg(all(test, feature = "worker-boundary-probe"))]
    test_main_thread: OwnedHandle,
    // Drops last, so parent-side IPC handles close before leases can be released.
    reaper: Reaper,
}
#[cfg(all(test, feature = "worker-boundary-probe"))]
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
        leases: Leases,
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
        let mut worker = Self::spawn(
            &worker,
            memory_limit,
            "",
            &app_container,
            WorkerRuntimeLimits::default(),
            cancel,
            Some(leases),
        )?;
        drop(launch_guard);
        worker.bootstrap(snapshot, cancel)?;
        Ok(worker)
    }

    #[cfg(all(test, feature = "worker-boundary-probe"))]
    #[allow(
        clippy::too_many_arguments,
        reason = "test-only probe launch mirrors the native launch inputs"
    )]
    pub(super) fn launch_probe(
        snapshot: &Snapshot,
        memory_limit: usize,
        cancel: &CancellationToken,
        leases: Leases,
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
        let mut worker = Self::spawn_probe(
            &worker_exe,
            memory_limit,
            &app_container,
            mode,
            runtime_limits,
            cancel,
            Some(leases),
        )?;
        drop(launch_guard);
        *observed_process = Some(duplicate(
            worker.reaper.process(),
            0,
            DUPLICATE_SAME_ACCESS,
        )?);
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
        let process = duplicate(worker.reaper.process(), 0, DUPLICATE_SAME_ACCESS)?;
        Ok((worker, process))
    }

    #[cfg(all(test, feature = "worker-boundary-probe"))]
    pub(super) fn launch_access_probe(
        snapshot: &Snapshot,
        memory_limit: usize,
        cancel: &CancellationToken,
        leases: Leases,
        path: &Path,
        port: u16,
    ) -> Result<(Self, OwnedHandle, u8), Error> {
        const HEADER: usize = 14;
        if path.as_os_str().len() > MAILBOX_BYTES {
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
            || payload_len > MAILBOX_BYTES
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
        let mut worker = Self::spawn(
            &worker_exe,
            memory_limit,
            "--boundary-probe",
            &app_container,
            WorkerRuntimeLimits::default(),
            cancel,
            Some(leases),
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
        let process = duplicate(worker.reaper.process(), 0, DUPLICATE_SAME_ACCESS)?;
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
        // Complete the primary probe first. A diagnostic-only timeout or API failure
        // cannot alter its validated socket status or denial bits.
        worker.finish_startup()?;
        let mut policy = [0; super::network_probe::BYTES];
        let policy_wait = Instant::now() + Duration::from_secs(2);
        worker.wall_clock_deadline = worker.wall_clock_deadline.min(policy_wait);
        let observed = worker.read(&mut policy, cancel);
        match observed {
            Ok(()) => super::network_probe::report(&policy),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(_) => diagnostic("boundary_probe.network_policy", "inconclusive_no_report", 0),
        }
        Ok((worker, process, denied as u8))
    }

    #[cfg(all(test, feature = "worker-boundary-probe"))]
    fn spawn_probe(
        executable: &Path,
        memory_limit: usize,
        app_container: &AppContainer,
        mode: CodecProbeMode,
        runtime_limits: WorkerRuntimeLimits,
        cancel: &CancellationToken,
        leases: Option<Leases>,
    ) -> Result<Self, Error> {
        let mode = match mode {
            CodecProbeMode::StallStartup => "--lifecycle-stall-connect",
            CodecProbeMode::StallInit => "--lifecycle-stall-init",
            CodecProbeMode::StallCodec | CodecProbeMode::DenyMemory | CodecProbeMode::BurnCpu => {
                "--lifecycle-probe"
            }
        };
        Self::spawn(
            executable,
            memory_limit,
            mode,
            app_container,
            runtime_limits,
            cancel,
            leases,
        )
    }

    fn spawn(
        executable: &Path,
        memory_limit: usize,
        mode: &str,
        app_container: &AppContainer,
        runtime_limits: WorkerRuntimeLimits,
        cancel: &CancellationToken,
        leases: Option<Leases>,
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
        let reservations = Reservations::new()?;
        let challenge = launch_challenge()?;
        let mut command = format!("{WORKER_EXE} {challenge:032x} {BOOTSTRAP_BYTES}");
        for address in reservations.locations() {
            write!(command, " {address:x}").map_err(|_| UNAVAILABLE)?;
        }
        if !mode.is_empty() {
            write!(command, " {mode}").map_err(|_| UNAVAILABLE)?;
        }
        let mut command: Vec<_> = command.encode_utf16().chain([0]).collect();
        let mut environment = worker_environment()?;
        let private_security = ObjectSecurity::new()?;
        let private_attributes = private_security.attributes();
        let mut reaper = Reaper::new(leases)?;
        let channel = Channel::parent(&private_security)?;

        // SAFETY: all calls use valid local buffers and OS-owned handles created here. The
        // AppContainer and single-process job are assigned atomically before the worker runs;
        // no controller handles are inherited.
        unsafe {
            let job = own_at(
                CreateJobObjectW(&private_attributes, ptr::null()),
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
            check_cancel(cancel)?;
            check_deadlines(Some(startup_deadline), wall_clock_deadline)?;
            if CreateProcessW(
                exe.as_ptr(),
                command.as_mut_ptr(),
                &private_attributes,
                &private_attributes,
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
            reaper.retain_process(OwnedHandle::from_raw_handle(process.hProcess));
            let thread_handle = OwnedHandle::from_raw_handle(process.hThread);
            let setup = (|| {
                check_cancel(cancel)?;
                check_deadlines(Some(startup_deadline), wall_clock_deadline)?;
                let process_handle = reaper.process();
                let handles = channel.child_handles(|source, access| {
                    duplicate_into(process_handle, source, access)
                })?;
                reservations.install(raw(process_handle), challenge, handles)?;
                let wall_timer = WallClockTimer::new(
                    &job,
                    process_handle,
                    wall_clock_deadline.saturating_duration_since(Instant::now()),
                    &private_security,
                )?;
                let startup_timer = WallClockTimer::new(
                    &job,
                    process_handle,
                    startup_deadline.saturating_duration_since(Instant::now()),
                    &private_security,
                )?;
                #[cfg(all(test, feature = "worker-boundary-probe"))]
                tests::observe_suspended_handoff(
                    process_handle,
                    &channel,
                    &job,
                    handles,
                    startup_deadline,
                )?;
                check_cancel(cancel)?;
                check_deadlines(Some(startup_deadline), wall_clock_deadline)?;
                if ResumeThread(raw(&thread_handle)) == u32::MAX {
                    return Err(UNAVAILABLE);
                }
                Ok((wall_timer, startup_timer))
            })();
            let (wall_timer, startup_timer) = match setup {
                Ok(timers) => timers,
                Err(error) => {
                    terminate(&job, reaper.process(), 1);
                    return Err(error);
                }
            };
            Ok(Self {
                job: Some(job),
                events,
                channel,
                challenge,
                startup_deadline,
                wall_clock_deadline,
                wall_timer: Some(wall_timer),
                startup_timer: Some(startup_timer),
                bootstrapped: false,
                #[cfg(all(test, feature = "worker-boundary-probe"))]
                test_main_thread: thread_handle,
                reaper,
            })
        }
    }

    fn bootstrap(&mut self, snapshot: &Snapshot, cancel: &CancellationToken) -> Result<(), Error> {
        let mut acknowledgement = [0; 16];
        self.read(&mut acknowledgement, cancel)?;
        if acknowledgement != self.challenge.to_le_bytes() {
            return Err(Error::PermissionDenied);
        }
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
        if !self
            .startup_timer
            .take()
            .is_some_and(|timer| timer.disarm())
        {
            return Err(Error::BudgetExceeded(
                ascii_core::BudgetKind::WorkerStartupTime,
            ));
        }
        if let Some(error) = self.deadline_error() {
            return Err(error);
        }
        self.bootstrapped = true;
        Ok(())
    }

    fn duplicate_into(&self, source: &OwnedHandle, access: u32) -> Result<usize, Error> {
        duplicate_into(self.reaper.process(), source, access)
    }

    pub(super) fn request(
        &mut self,
        mut request: &[u8],
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        while !request.is_empty() {
            self.check_running(cancel)?;
            let startup = (!self.bootstrapped).then_some(self.startup_deadline);
            let process = self.reaper.process();
            let wall = self.wall_clock_deadline;
            let sent = self
                .channel
                .tx
                .write_with(request, |event| {
                    wait_for_peer(event, process, startup, wall, cancel)
                })
                .map_err(|error| self.transport_failure(error))?;
            request = &request[sent..];
        }
        self.check_running(cancel)
    }

    pub(super) fn read(
        &mut self,
        mut output: &mut [u8],
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        while !output.is_empty() {
            self.check_running(cancel)?;
            let startup = (!self.bootstrapped).then_some(self.startup_deadline);
            let process = self.reaper.process();
            let wall = self.wall_clock_deadline;
            let received = self
                .channel
                .rx
                .read_with(output, |event| {
                    wait_for_peer(event, process, startup, wall, cancel)
                })
                .map_err(|error| self.transport_failure(error))?;
            output = &mut output[received..];
        }
        self.check_running(cancel)
    }

    fn check_running(&mut self, cancel: &CancellationToken) -> Result<(), Error> {
        check_cancel(cancel)
            .and_then(|()| {
                check_deadlines(
                    (!self.bootstrapped).then_some(self.startup_deadline),
                    self.wall_clock_deadline,
                )
            })
            .map_err(|error| self.transport_failure(error))
    }

    fn deadline_error(&self) -> Option<Error> {
        check_deadlines(
            (!self.bootstrapped).then_some(self.startup_deadline),
            self.wall_clock_deadline,
        )
        .err()
    }

    fn transport_failure(&mut self, error: Error) -> Error {
        let error = if error == UNAVAILABLE {
            self.failure()
        } else {
            error
        };
        self.terminate();
        error
    }

    fn terminate(&mut self) {
        self.startup_timer.take();
        self.wall_timer.take();
        if let Some(job) = self.job.take() {
            terminate(&job, self.reaper.process(), 1);
        }
    }

    pub(super) fn failure(&self) -> Error {
        if let Some(error) = self.deadline_error() {
            return error;
        }
        #[cfg(any(test, feature = "worker-diagnostics"))]
        if unsafe { WaitForSingleObject(raw(self.reaper.process()), 0) } == WAIT_OBJECT_0 {
            let mut exit_code = 0;
            if unsafe { GetExitCodeProcess(raw(self.reaper.process()), &mut exit_code) } != 0 {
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

#[cfg(all(test, feature = "worker-boundary-probe"))]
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

fn check_deadlines(startup: Option<Instant>, wall: Instant) -> Result<(), Error> {
    let now = Instant::now();
    if startup.is_some_and(|deadline| now >= deadline) {
        Err(Error::BudgetExceeded(
            ascii_core::BudgetKind::WorkerStartupTime,
        ))
    } else if now >= wall {
        Err(Error::BudgetExceeded(
            ascii_core::BudgetKind::WorkerWallClockTime,
        ))
    } else {
        Ok(())
    }
}

fn wait_for_peer(
    event: &OwnedHandle,
    process: &OwnedHandle,
    startup: Option<Instant>,
    wall: Instant,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let handles = [raw(event), raw(process)];
    loop {
        check_cancel(cancel)?;
        check_deadlines(startup, wall)?;
        // Wait for readiness and process exit concurrently, and poll cancellation within 5 ms.
        let result =
            unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, 5) };
        if result == WAIT_OBJECT_0 {
            check_cancel(cancel)?;
            return check_deadlines(startup, wall);
        }
        if result != WAIT_TIMEOUT {
            check_cancel(cancel)?;
            check_deadlines(startup, wall)?;
            return Err(UNAVAILABLE);
        }
    }
}

fn launch_challenge() -> Result<u128, Error> {
    let mut challenge = [0; 16];
    let status = unsafe {
        BCryptGenRandom(
            ptr::null_mut(),
            challenge.as_mut_ptr(),
            challenge.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        #[cfg(any(test, feature = "worker-diagnostics"))]
        diagnostic("bootstrap.challenge", "ntstatus", status as u32);
        return Err(UNAVAILABLE);
    }
    Ok(u128::from_le_bytes(challenge))
}

fn duplicate_into(
    process: &OwnedHandle,
    source: &OwnedHandle,
    access: u32,
) -> Result<usize, Error> {
    let mut target = ptr::null_mut();
    // SAFETY: both owned handles are live. The non-inheritable duplicate belongs exclusively
    // to the capped child and closes on failure when the child is terminated.
    if unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            raw(source),
            raw(process),
            &mut target,
            access,
            0,
            0,
        )
    } == 0
        || target.is_null()
    {
        #[cfg(any(test, feature = "worker-diagnostics"))]
        diagnostic("bootstrap.duplicate", "win32", unsafe { GetLastError() });
        return Err(UNAVAILABLE);
    }
    Ok(target as usize)
}

pub(super) fn duplicate(
    source: &OwnedHandle,
    access: u32,
    options: u32,
) -> Result<OwnedHandle, Error> {
    duplicate_local(raw(source), access, options)
}

pub(super) fn duplicate_local(
    source: HANDLE,
    access: u32,
    options: u32,
) -> Result<OwnedHandle, Error> {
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

pub(super) fn own(handle: HANDLE) -> Result<OwnedHandle, Error> {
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

pub(super) fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle()
}

#[cfg(all(test, feature = "worker-boundary-probe"))]
mod tests {
    use std::{cell::RefCell, thread, time::Duration};

    use windows_sys::Win32::{
        Foundation::{
            CompareObjectHandles, ERROR_ACCESS_DENIED, ERROR_INVALID_HANDLE, GetHandleInformation,
            HANDLE_FLAG_INHERIT,
        },
        Security::{
            GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY,
            TOKEN_STATISTICS, TokenElevation, TokenStatistics,
        },
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        System::Threading::{
            CreateEventW, GetProcessId, GetThreadId, OpenProcess, OpenProcessToken, OpenThread,
            PROCESS_CREATE_THREAD, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE, PROCESS_VM_OPERATION, PROCESS_VM_READ,
            PROCESS_VM_WRITE, STARTUPINFOW, THREAD_GET_CONTEXT, THREAD_SET_CONTEXT,
            THREAD_SUSPEND_RESUME, THREAD_TERMINATE, TerminateProcess,
        },
    };

    use super::*;

    const CAP: usize = 32 * 1024 * 1024;
    const EXIT: &str = "--worker-test-early-exit";
    const TIMEOUT_MS: u32 = 10_000;
    const WRITE_DAC: u32 = 0x0004_0000;
    const ACL_OBSERVER_ENV: &str = "ASCIIWALL_TEST_ACL_OBSERVER";
    const ACL_TEST: &str = "video::process::tests::boundary_contract_worker_private_channel_denies_same_logon_process_access";
    const ACL_OBSERVED: u32 = 73;
    const OBSERVER_TIMEOUT_MS: u32 = 5_000;

    type HandoffHook = Box<
        dyn FnOnce(&OwnedHandle, &Channel, &OwnedHandle, [usize; 6], Instant) -> Result<(), Error>,
    >;

    thread_local! {
        // Installed only in the requesting test thread and consumed at the launch point.
        static HANDOFF_HOOK: RefCell<Option<HandoffHook>> = const { RefCell::new(None) };
    }

    pub(super) fn observe_suspended_handoff(
        process: &OwnedHandle,
        channel: &Channel,
        job: &OwnedHandle,
        handles: [usize; 6],
        startup_deadline: Instant,
    ) -> Result<(), Error> {
        // Drop the RefCell borrow before invoking external test code.
        let hook = HANDOFF_HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(observe) = hook {
            observe(process, channel, job, handles, startup_deadline)
        } else {
            Ok(())
        }
    }

    struct HandoffRegistration;

    impl HandoffRegistration {
        fn install(hook: HandoffHook) -> Self {
            HANDOFF_HOOK.with(|slot| {
                let mut slot = slot.borrow_mut();
                assert!(slot.is_none());
                *slot = Some(hook);
            });
            Self
        }
    }

    impl Drop for HandoffRegistration {
        fn drop(&mut self) {
            HANDOFF_HOOK.with(|slot| drop(slot.borrow_mut().take()));
        }
    }

    struct InheritanceAudit {
        process: OwnedHandle,
        job: (usize, OwnedHandle),
        process_slot: usize,
        snapshot: (usize, OwnedHandle),
        // Pair each exact controller-side handle-table slot with a retained duplicate.
        mailboxes: [(usize, OwnedHandle); 6],
        child_handles: [usize; 6],
        observer_job: OwnedHandle,
    }

    impl InheritanceAudit {
        fn run(self, exe: &Path, deadline: Instant) {
            assert_eq!(
                unsafe { WaitForSingleObject(raw(&self.process), 0) },
                WAIT_TIMEOUT
            );
            // Confirm that every installed child-local handle already names its expected
            // mailbox object. The worker cannot run until this audit reports success.
            for ((_, expected), value) in self.mailboxes.iter().zip(self.child_handles) {
                let mut remote = ptr::null_mut();
                assert_ne!(
                    unsafe {
                        DuplicateHandle(
                            raw(&self.process),
                            value as HANDLE,
                            GetCurrentProcess(),
                            &mut remote,
                            0,
                            0,
                            DUPLICATE_SAME_ACCESS,
                        )
                    },
                    0
                );
                let remote = own(remote).unwrap();
                assert_ne!(
                    unsafe { CompareObjectHandles(raw(expected), raw(&remote)) },
                    0
                );
            }
            assert!(
                Instant::now() < deadline,
                "pre-resume inheritance audit timed out"
            );
            let observer = BroadInheritanceChild::spawn(exe, &self.observer_job);
            assert!(
                observer.inherited(raw(&observer.sentinel), &observer.sentinel),
                "observer did not inherit the positive control"
            );
            for (value, expected) in &self.mailboxes {
                assert!(
                    !observer.inherited(*value as HANDLE, expected),
                    "observer inherited a private mailbox"
                );
            }
            assert!(!observer.inherited(self.snapshot.0 as HANDLE, &self.snapshot.1));
            assert!(!observer.inherited(self.job.0 as HANDLE, &self.job.1));
            assert!(!observer.inherited(self.process_slot as HANDLE, &self.process));
            assert_eq!(
                unsafe { WaitForSingleObject(raw(&self.process), 0) },
                WAIT_TIMEOUT
            );
            // The observer is never resumed. Its normal return and assertion unwind both
            // trigger bounded termination/reap in TestChild::drop.
            drop(observer);
            assert!(
                Instant::now() < deadline,
                "pre-resume inheritance audit did not finish in time"
            );
        }
    }

    fn assert_non_inheritable(handle: &OwnedHandle) {
        let mut flags = 0;
        assert_ne!(unsafe { GetHandleInformation(raw(handle), &mut flags) }, 0);
        assert_eq!(
            flags & HANDLE_FLAG_INHERIT,
            0,
            "private controller handle is inheritable"
        );
    }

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
        assert_non_inheritable(&snapshot.mapping);
        let snapshot_slot = raw(&snapshot.mapping) as usize;
        let snapshot_handle = duplicate(&snapshot.mapping, 0, DUPLICATE_SAME_ACCESS).unwrap();
        let app_container = AppContainer::create().unwrap();
        let launch = WorkerRuntimeLimits::default();
        let deadline = Instant::now() + launch.startup;
        let observer_job = own(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) }).unwrap();
        let mut observer_limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        observer_limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        assert_ne!(
            unsafe {
                SetInformationJobObject(
                    raw(&observer_job),
                    JobObjectExtendedLimitInformation,
                    (&raw const observer_limits).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            },
            0
        );
        let observer_job_for_hook = duplicate(&observer_job, 0, DUPLICATE_SAME_ACCESS).unwrap();
        let (observe, request) = std::sync::mpsc::sync_channel::<(InheritanceAudit, Instant)>(1);
        let (report, result) = std::sync::mpsc::sync_channel(1);
        let (retain, retained) = std::sync::mpsc::sync_channel(1);
        let (report_panic, observer_panic) = std::sync::mpsc::sync_channel(1);
        thread::spawn(move || {
            if let Ok((audit, handoff_deadline)) = request.recv_timeout(launch.startup) {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    audit.run(&exe, handoff_deadline)
                }));
                let _ = report.try_send(outcome);
            }
        });
        let hook = HandoffRegistration::install(Box::new(
            move |process, channel, job, child_handles, worker_deadline| {
                let deadline = deadline.min(worker_deadline);
                retain
                    .try_send(duplicate(process, 0, DUPLICATE_SAME_ACCESS)?)
                    .map_err(|_| UNAVAILABLE)?;
                // Return an error on any failed assertion, so the suspended worker is
                // terminated before the test observes that panic.
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let audit_process = duplicate(process, 0, DUPLICATE_SAME_ACCESS)?;
                    let audit_job = duplicate(job, 0, DUPLICATE_SAME_ACCESS)?;
                    let mut mailboxes = Vec::new();
                    for handle in channel.parent_handles() {
                        assert_non_inheritable(handle);
                        mailboxes.push((
                            raw(handle) as usize,
                            duplicate(handle, 0, DUPLICATE_SAME_ACCESS)?,
                        ));
                    }
                    assert_non_inheritable(process);
                    assert_non_inheritable(job);
                    observe
                        .try_send((
                            InheritanceAudit {
                                process: audit_process,
                                process_slot: raw(process) as usize,
                                job: (raw(job) as usize, audit_job),
                                snapshot: (snapshot_slot, snapshot_handle),
                                mailboxes: mailboxes.try_into().map_err(|_| UNAVAILABLE)?,
                                child_handles,
                                observer_job: observer_job_for_hook,
                            },
                            deadline,
                        ))
                        .map_err(|_| UNAVAILABLE)?;
                    match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(panic)) => std::panic::resume_unwind(panic),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(
                            Error::BudgetExceeded(ascii_core::BudgetKind::WorkerStartupTime),
                        ),
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(UNAVAILABLE),
                    }
                }));
                match outcome {
                    Ok(result) => result,
                    Err(panic) => {
                        let _ = report_panic.try_send(panic);
                        Err(UNAVAILABLE)
                    }
                }
            },
        ));
        let started = Worker::spawn_probe(
            &worker_exe,
            CAP,
            &app_container,
            CodecProbeMode::StallCodec,
            launch,
            &CancellationToken::new(),
            None,
        );
        drop(hook);
        // Healthy completion implies the observer already exited. On timeout, terminate
        // the observer job too. The audit owns a retained job handle through CreateProcessW,
        // so if Windows returns late, its suspended child is still cleaned up by TestChild.
        if started.is_err() {
            unsafe {
                windows_sys::Win32::System::JobObjects::TerminateJobObject(raw(&observer_job), 1)
            };
        }
        let process = retained.try_recv().ok();
        let panic = observer_panic.try_recv().ok();
        if let Some(panic) = panic {
            assert!(
                started.is_err(),
                "observer failure did not abort the worker launch"
            );
            assert_eq!(
                unsafe { WaitForSingleObject(raw(process.as_ref().unwrap()), TIMEOUT_MS) },
                WAIT_OBJECT_0
            );
            std::panic::resume_unwind(panic);
        }
        let Some(process) = process else {
            panic!("worker launch did not reach the suspended handoff");
        };
        let bootstrap = started.map(|mut worker| bootstrap(&mut worker, &snapshot));
        assert_eq!(
            unsafe { WaitForSingleObject(raw(&process), TIMEOUT_MS) },
            WAIT_OBJECT_0
        );
        assert!(
            matches!(bootstrap, Ok(Ok(()))),
            "suspended handoff failed: {bootstrap:?}"
        );
    }
    #[test]
    #[ignore = "Windows native worker ACL probe; run as a non-elevated user with the staged worker"]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_worker_private_channel_denies_same_logon_process_access() {
        if let Ok(ids) = std::env::var(ACL_OBSERVER_ENV) {
            observe_worker_acl(&ids);
            // A wrong filter or skipped libtest exits zero, not this exact success status.
            std::process::exit(ACL_OBSERVED as i32);
        }
        let owner_pid = std::process::id();
        let _ = unelevated_logon(unsafe { GetCurrentProcess() });
        let exe = std::env::current_exe().unwrap();
        let worker_exe = exe.parent().unwrap().join(WORKER_EXE);
        let app_container = AppContainer::create().unwrap();
        let mut worker = Worker::spawn_probe(
            &worker_exe,
            CAP,
            &app_container,
            CodecProbeMode::StallCodec,
            WorkerRuntimeLimits::default(),
            &CancellationToken::new(),
            None,
        )
        .unwrap();
        let worker_pid = unsafe { GetProcessId(raw(worker.reaper.process())) };
        let control = TestChild::spawn(
            &exe,
            None,
            &mut worker_environment().unwrap(),
            false,
            CREATE_SUSPENDED,
        );
        let control_pid = unsafe { GetProcessId(raw(&control.process)) };
        assert_ne!(worker_pid, 0);
        assert_ne!(control_pid, 0);
        // Pin the thread's kernel object as well as the process for the duration of the
        // observer. The test never reopens an ID that can be reused underneath it.
        let worker_thread = &worker.test_main_thread;
        assert_eq!(
            unsafe { WaitForSingleObject(raw(worker_thread), 0) },
            WAIT_TIMEOUT
        );
        let command = format!("ascii-media-test --ignored --exact {ACL_TEST} --nocapture");
        // The fresh process receives IDs only, with handle inheritance off. Its explicit
        // environment is sorted and contains no worker address candidates or capabilities.
        let thread_id = |handle: &OwnedHandle| {
            // SAFETY: the retained creation handle identifies this test-owned thread.
            unsafe { GetThreadId(raw(handle)) }
        };
        let ids = format!(
            "{ACL_OBSERVER_ENV}={owner_pid} {worker_pid} {} {control_pid} {}",
            thread_id(worker_thread),
            thread_id(&control.main_thread),
        );
        let mut environment: Vec<_> = ids.encode_utf16().chain([0]).collect();
        environment.extend(worker_environment().unwrap());
        let observer = TestChild::spawn(&exe, Some(&command), &mut environment, false, 0);
        assert_eq!(
            observer.wait(OBSERVER_TIMEOUT_MS),
            WAIT_OBJECT_0,
            "ACL observer timed out"
        );
        let mut code = 0;
        assert_ne!(
            unsafe { GetExitCodeProcess(raw(&observer.process), &mut code) },
            0
        );
        assert_eq!(
            code, ACL_OBSERVED,
            "separate process did not confirm the denied and allowed opens"
        );
        assert_eq!(
            unsafe { WaitForSingleObject(raw(worker.reaper.process()), 0) },
            WAIT_TIMEOUT
        );
        assert_eq!(
            unsafe { WaitForSingleObject(raw(worker_thread), 0) },
            WAIT_TIMEOUT
        );
        assert_eq!(bootstrap(&mut worker, &snapshot()), Ok(()));
        let process = duplicate(worker.reaper.process(), 0, DUPLICATE_SAME_ACCESS).unwrap();
        drop(worker);
        assert_eq!(
            unsafe { WaitForSingleObject(raw(&process), TIMEOUT_MS) },
            WAIT_OBJECT_0
        );
    }

    fn observe_worker_acl(ids: &str) {
        let mut ids = ids.split_ascii_whitespace();
        let [owner_pid, worker_pid, worker_tid, control_pid, control_tid]: [u32; 5] =
            std::array::from_fn(|_| ids.next().unwrap().parse().unwrap());
        assert!(ids.next().is_none());
        let observer_pid = std::process::id();
        assert!(
            [owner_pid, worker_pid, worker_tid, control_pid, control_tid]
                .iter()
                .all(|id| *id != 0)
        );
        assert!(![observer_pid, owner_pid, control_pid].contains(&worker_pid));
        assert!(![observer_pid, owner_pid].contains(&control_pid));
        assert_ne!(worker_tid, control_tid);

        // Verify ancestry and thread ownership before doing any of the sensitive opens:
        // both targets must be children of our own test launcher.
        let listing =
            own(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS | TH32CS_SNAPTHREAD, 0) })
                .unwrap();
        let mut process = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = unsafe { Process32FirstW(raw(&listing), &mut process) };
        let mut related = [false; 3];
        for _ in 0..65_536 {
            if more == 0 || related.iter().all(|seen| *seen) {
                break;
            }
            if process.th32ParentProcessID == owner_pid {
                for (seen, id) in related
                    .iter_mut()
                    .zip([observer_pid, worker_pid, control_pid])
                {
                    *seen |= process.th32ProcessID == id;
                }
            }
            more = unsafe { Process32NextW(raw(&listing), &mut process) };
        }
        assert_eq!(
            related, [true; 3],
            "targets must be sibling processes of this observer"
        );
        // THREADENTRY32 permits short entries; only inspect an entry with its owner field.
        const THREAD_OWNER_END: u32 =
            (std::mem::offset_of!(THREADENTRY32, th32OwnerProcessID) + size_of::<u32>()) as u32;
        let mut thread = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut more = unsafe { Thread32First(raw(&listing), &mut thread) };
        let mut related = [false; 2];
        for _ in 0..65_536 {
            if more == 0 || related.iter().all(|seen| *seen) {
                break;
            }
            if thread.dwSize >= THREAD_OWNER_END {
                for (seen, (pid, tid)) in related
                    .iter_mut()
                    .zip([(worker_pid, worker_tid), (control_pid, control_tid)])
                {
                    *seen |= (thread.th32OwnerProcessID, thread.th32ThreadID) == (pid, tid);
                }
            }
            thread.dwSize = size_of::<THREADENTRY32>() as u32;
            more = unsafe { Thread32Next(raw(&listing), &mut thread) };
        }
        assert_eq!(
            related, [true; 2],
            "probe threads must belong to those sibling processes"
        );

        let launcher =
            own(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, owner_pid) }).unwrap();
        assert_eq!(
            unelevated_logon(unsafe { GetCurrentProcess() }),
            unelevated_logon(raw(&launcher))
        );
        for access in [
            PROCESS_DUP_HANDLE,
            PROCESS_VM_READ,
            PROCESS_VM_WRITE,
            PROCESS_VM_OPERATION,
            PROCESS_CREATE_THREAD,
            PROCESS_SUSPEND_RESUME,
            PROCESS_TERMINATE,
            WRITE_DAC,
        ] {
            // Open and immediately close the matching unrestricted test control; never
            // exercise any of the requested capabilities on either target.
            assert!(
                own(unsafe { OpenProcess(access, 0, control_pid) }).is_ok(),
                "unrestricted process control did not grant 0x{access:x}"
            );
            assert_access_denied(unsafe { OpenProcess(access, 0, worker_pid) }, access);
        }
        for access in [
            THREAD_GET_CONTEXT,
            THREAD_SET_CONTEXT,
            THREAD_SUSPEND_RESUME,
            THREAD_TERMINATE,
            WRITE_DAC,
        ] {
            assert!(
                own(unsafe { OpenThread(access, 0, control_tid) }).is_ok(),
                "unrestricted thread control did not grant 0x{access:x}"
            );
            assert_access_denied(unsafe { OpenThread(access, 0, worker_tid) }, access);
        }
    }

    fn assert_access_denied(handle: HANDLE, access: u32) {
        let status = unsafe { GetLastError() };
        assert!(
            own(handle).is_err(),
            "sensitive access 0x{access:x} was granted"
        );
        assert_eq!(status, ERROR_ACCESS_DENIED);
    }

    fn unelevated_logon(process: HANDLE) -> (i32, u32) {
        let mut token = ptr::null_mut();
        assert_ne!(
            unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) },
            0
        );
        let token = own(token).unwrap();
        let mut size = 0;
        let mut elevation = TOKEN_ELEVATION::default();
        assert_ne!(
            unsafe {
                GetTokenInformation(
                    raw(&token),
                    TokenElevation,
                    (&raw mut elevation).cast(),
                    size_of::<TOKEN_ELEVATION>() as u32,
                    &mut size,
                )
            },
            0
        );
        assert_eq!(
            elevation.TokenIsElevated, 0,
            "run the ACL probe without elevation"
        );
        let mut stats = TOKEN_STATISTICS::default();
        assert_ne!(
            unsafe {
                GetTokenInformation(
                    raw(&token),
                    TokenStatistics,
                    (&raw mut stats).cast(),
                    size_of::<TOKEN_STATISTICS>() as u32,
                    &mut size,
                )
            },
            0
        );
        (
            stats.AuthenticationId.HighPart,
            stats.AuthenticationId.LowPart,
        )
    }
    #[test]
    #[ignore = "requires an AppContainer-readable test executable; run explicitly on a staged Windows host"]
    #[cfg(feature = "worker-boundary-probe")]
    fn boundary_contract_worker_bootstrap_reports_early_exit() {
        let exe = std::env::current_exe().unwrap();
        let worker_exe = exe.parent().unwrap().join(WORKER_EXE);
        let app_container = AppContainer::create().unwrap();
        let mut worker = Worker::spawn(
            &worker_exe,
            CAP,
            EXIT,
            &app_container,
            WorkerRuntimeLimits::default(),
            &CancellationToken::new(),
            None,
        )
        .unwrap();
        assert_eq!(bootstrap(&mut worker, &snapshot()), Err(UNAVAILABLE));
        // SAFETY: the retained handle belongs to the test's own self-exiting worker.
        assert_eq!(
            unsafe { WaitForSingleObject(raw(worker.reaper.process()), TIMEOUT_MS) },
            WAIT_OBJECT_0
        );
    }

    #[test]
    #[ignore = "requires the staged AppContainer worker; exercises pre-snapshot channel validation"]
    fn boundary_contract_worker_bootstrap_rejects_wrong_acknowledgement() {
        let exe = std::env::current_exe().unwrap();
        let worker_exe = exe.parent().unwrap().join(WORKER_EXE);
        let app_container = AppContainer::create().unwrap();
        let mut worker = Worker::spawn_probe(
            &worker_exe,
            CAP,
            &app_container,
            CodecProbeMode::StallCodec,
            WorkerRuntimeLimits::default(),
            &CancellationToken::new(),
            None,
        )
        .unwrap();
        worker.challenge ^= 1;
        assert_eq!(
            bootstrap(&mut worker, &snapshot()),
            Err(Error::PermissionDenied)
        );
        let process = duplicate(worker.reaper.process(), 0, DUPLICATE_SAME_ACCESS).unwrap();
        drop(worker);
        assert_eq!(
            unsafe { WaitForSingleObject(raw(&process), TIMEOUT_MS) },
            WAIT_OBJECT_0
        );
    }

    struct BroadInheritanceChild {
        child: TestChild,
        sentinel: OwnedHandle,
    }

    impl BroadInheritanceChild {
        fn spawn(exe: &Path, job: &OwnedHandle) -> Self {
            // This sole test intentionally uses broad inheritance, with a positive control
            // handle. The child stays suspended and never uses any inherited handle.
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: ptr::null_mut(),
                bInheritHandle: 1,
            };
            let sentinel = own(unsafe { CreateEventW(&attributes, 1, 0, ptr::null()) }).unwrap();
            let child = TestChild::spawn_inner(
                exe,
                None,
                &mut worker_environment().unwrap(),
                true,
                CREATE_SUSPENDED,
                Some(job),
            );
            Self { child, sentinel }
        }

        fn inherited(&self, value: HANDLE, original: &OwnedHandle) -> bool {
            let mut inherited = ptr::null_mut();
            // SAFETY: use the original handle number only in our own suspended test child.
            // Compare the duplicated object's kernel identity, not just its numeric value.
            unsafe {
                let duplicated = DuplicateHandle(
                    raw(&self.child.process),
                    value,
                    GetCurrentProcess(),
                    &mut inherited,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                );
                if duplicated == 0 {
                    assert_eq!(
                        GetLastError(),
                        ERROR_INVALID_HANDLE,
                        "could not inspect inheritance"
                    );
                    return false;
                }
                let inherited = own(inherited).unwrap();
                CompareObjectHandles(raw(original), raw(&inherited)) != 0
            }
        }
    }

    struct TestChild {
        process: OwnedHandle,
        main_thread: OwnedHandle,
    }

    impl TestChild {
        fn spawn(
            exe: &Path,
            command: Option<&str>,
            environment: &mut [u16],
            inherit: bool,
            flags: u32,
        ) -> Self {
            Self::spawn_inner(exe, command, environment, inherit, flags, None)
        }

        fn spawn_inner(
            exe: &Path,
            command: Option<&str>,
            environment: &mut [u16],
            inherit: bool,
            mut flags: u32,
            job: Option<&OwnedHandle>,
        ) -> Self {
            let exe: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
            let mut command =
                command.map(|value| value.encode_utf16().chain([0]).collect::<Vec<_>>());
            let command = command.as_mut().map_or(ptr::null_mut(), Vec::as_mut_ptr);
            // SAFETY: this is the exact test executable, and all local inputs remain live.
            unsafe {
                let mut jobs = [job.map_or(ptr::null_mut(), raw)];
                let mut attributes = if job.is_some() {
                    let mut list = Attributes::new(1).unwrap();
                    list.set(
                        "test.observer_job",
                        PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                        &mut jobs,
                    )
                    .unwrap();
                    flags |= EXTENDED_STARTUPINFO_PRESENT;
                    Some(list)
                } else {
                    None
                };
                let mut startup: STARTUPINFOEXW = zeroed();
                if let Some(list) = attributes.as_mut() {
                    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
                    startup.lpAttributeList = list.list();
                } else {
                    startup.StartupInfo.cb = size_of::<STARTUPINFOW>() as u32;
                }
                let mut info: PROCESS_INFORMATION = zeroed();
                assert_ne!(
                    CreateProcessW(
                        exe.as_ptr(),
                        command,
                        ptr::null(),
                        ptr::null(),
                        i32::from(inherit),
                        flags | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                        environment.as_mut_ptr().cast(),
                        ptr::null(),
                        &startup.StartupInfo,
                        &mut info
                    ),
                    0
                );
                Self {
                    process: OwnedHandle::from_raw_handle(info.hProcess),
                    main_thread: OwnedHandle::from_raw_handle(info.hThread),
                }
            }
        }

        fn wait(&self, timeout: u32) -> u32 {
            unsafe { WaitForSingleObject(raw(&self.process), timeout) }
        }
    }

    impl Drop for TestChild {
        fn drop(&mut self) {
            if self.wait(0) != WAIT_OBJECT_0 {
                // SAFETY: use only the retained handle to our own test child.
                unsafe { TerminateProcess(raw(&self.process), 1) };
                let result = self.wait(TIMEOUT_MS);
                if !std::thread::panicking() {
                    assert_eq!(result, WAIT_OBJECT_0, "test child was not reaped");
                }
            }
        }
    }
}
