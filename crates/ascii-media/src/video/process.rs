use std::{
    mem::{size_of, zeroed},
    os::windows::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{self, NonNull},
    slice,
};

use ascii_core::{CancellationToken, Error};
use windows_sys::Win32::{
    Foundation::{
        DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError,
        HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
    Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_FIRST_PIPE_INSTANCE,
        FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND, ReadFile, WriteFile,
    },
    System::{
        IO::{CancelIoEx, CreateIoCompletionPort, GetOverlappedResult, GetQueuedCompletionStatus, OVERLAPPED},
        JobObjects::{
            CreateJobObjectW, JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
            JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
            JobObjectAssociateCompletionPortInformation, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
        Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
            MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
        },
        Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS},
        SystemInformation::{GetSystemInfo, SYSTEM_INFO},
        SystemServices::{JOB_OBJECT_MSG_JOB_MEMORY_LIMIT, JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT},
        Threading::{
            CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
            InitializeProcThreadAttributeList, ResetEvent,
            LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            PROC_THREAD_ATTRIBUTE_JOB_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
            WaitForSingleObject,
        },
    },
};

use super::{RASTER_LIMIT, check_cancel};

pub(super) const UNAVAILABLE: Error = Error::TemporarilyUnavailable;
const PIPE_BYTES: u32 = 4096;
/// Two bounded pipes and a page of fixed per-session parent-side control bookkeeping.
pub(super) const CONTROL_BYTES: u64 = PIPE_BYTES as u64 * 3;
/// Application admission floor for a complete OS process, not a measured codec memory estimate.
pub(super) const MIN_WORKER_BYTES: u64 = 8 * 1024 * 1024;
const WORKER_EXE: &str = "ascii-media-video-worker.exe";
const LIBRARIES: [&str; 3] = ["avutil-61.dll", "avcodec-63.dll", "avformat-63.dll"];

pub(super) fn page_bytes(bytes: u64) -> Result<u64, Error> {
    // SAFETY: GetSystemInfo initializes this writable fixed-size structure.
    let page = unsafe {
        let mut info: SYSTEM_INFO = zeroed();
        GetSystemInfo(&mut info);
        u64::from(info.dwPageSize)
    };
    bytes.checked_next_multiple_of(page).ok_or(Error::SizeOverflow)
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
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.pointer.as_ptr().cast() }) };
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
            CreateFileMappingW(INVALID_HANDLE_VALUE, ptr::null(), PAGE_READWRITE,
                (bytes >> 32) as u32, bytes as u32, ptr::null())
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
        let mapping = duplicate(&mapping, FILE_MAP_READ, false, 0)?;
        Snapshot::map(mapping, len)
    }
}

/// Maps the explicitly inherited section of a worker already under a kernel commit cap.
///
/// Safety: the caller must have launched this worker with an immutable published section.
pub(super) unsafe fn inherited_snapshot(handle: usize, len: usize) -> Result<Snapshot, Error> {
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    let required = JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_JOB_MEMORY
        | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
    // SAFETY: a null job handle queries the caller's associated job, not an arbitrary job.
    if unsafe {
        QueryInformationJobObject(ptr::null_mut(), JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(), size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ptr::null_mut())
    } == 0 || limits.BasicLimitInformation.LimitFlags & required != required
        || limits.BasicLimitInformation.ActiveProcessLimit != 1
        || limits.ProcessMemoryLimit == 0 || limits.JobMemoryLimit == 0
    {
        return Err(UNAVAILABLE);
    }
    let mut owned = ptr::null_mut();
    // SAFETY: the OS validates this raw number, and duplicates rather than takes ownership
    // of the supplied handle. The duplicate only allows read mapping.
    unsafe {
        let process = GetCurrentProcess();
        if DuplicateHandle(process, handle as HANDLE, process, &mut owned, FILE_MAP_READ, 0, 0) == 0 {
            return Err(UNAVAILABLE);
        }
    }
    Snapshot::map(own(owned)?, len)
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
    input: OwnedHandle,
    output: OwnedHandle,
    io_event: OwnedHandle,
}

impl Worker {
    pub(super) fn launch(snapshot: &Snapshot, memory_limit: usize) -> Result<Self, Error> {
        let exe = std::env::current_exe().map_err(|_| UNAVAILABLE)?;
        let dir = exe.parent().ok_or(UNAVAILABLE)?;
        let worker = dir.join(WORKER_EXE);
        for name in [WORKER_EXE].into_iter().chain(LIBRARIES) {
            let file = std::fs::symlink_metadata(dir.join(name)).map_err(|_| UNAVAILABLE)?;
            if !file.is_file() || file.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(UNAVAILABLE);
            }
        }
        Self::start(&worker, snapshot, memory_limit, #[cfg(test)] None)
    }

    #[cfg(test)]
    pub(super) fn launch_probe(
        snapshot: &Snapshot,
        memory_limit: usize,
        ready: &OwnedHandle,
        deny_commit: bool,
    ) -> Result<(Self, OwnedHandle), Error> {
        let exe = std::env::current_exe().map_err(|_| UNAVAILABLE)?;
        let worker = Self::start(&exe, snapshot, memory_limit, Some((ready, deny_commit)))?;
        let process = duplicate(&worker.process, 0, false, DUPLICATE_SAME_ACCESS)?;
        Ok((worker, process))
    }

    fn start(
        executable: &Path,
        snapshot: &Snapshot,
        memory_limit: usize,
        #[cfg(test)] probe: Option<(&OwnedHandle, bool)>,
    ) -> Result<Self, Error> {
        let dir = executable.parent().ok_or(UNAVAILABLE)?;
        let exe: Vec<_> = executable.as_os_str().encode_wide().chain([0]).collect();
        let cwd: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
        let (parent_in, child_in) = worker_pipe(PIPE_ACCESS_OUTBOUND, GENERIC_READ)?;
        let (parent_out, child_out) = worker_pipe(PIPE_ACCESS_INBOUND, GENERIC_WRITE)?;
        let inherited = duplicate(&snapshot.mapping, FILE_MAP_READ, true, 0)?;
        let command_line = format!("{WORKER_EXE} {} {}", raw(&inherited) as usize, snapshot.view.len);
        #[cfg(test)]
        let command_line = if probe.is_some() {
            "ascii-media-unit-test --ignored --exact video::tests::codec_probe_child".into()
        } else {
            command_line
        };
        let mut command: Vec<_> = command_line.encode_utf16().chain([0]).collect();

        // SAFETY: all calls use valid local buffers and OS-owned handles created here; only
        // the declared read-only section and child pipe ends can be inherited by this worker.
        unsafe {
            let io_event = own(CreateEventW(ptr::null(), 1, 0, ptr::null()))?;
            let job = own(CreateJobObjectW(ptr::null(), ptr::null()))?;
            let events = own(CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 1))?;
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY
                | JOB_OBJECT_LIMIT_JOB_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            limits.BasicLimitInformation.ActiveProcessLimit = 1;
            limits.ProcessMemoryLimit = memory_limit;
            limits.JobMemoryLimit = memory_limit;
            let events_info = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
                CompletionKey: ptr::null_mut(),
                CompletionPort: raw(&events),
            };
            if SetInformationJobObject(raw(&job), JobObjectExtendedLimitInformation,
                (&raw const limits).cast(), size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32) == 0
                || SetInformationJobObject(raw(&job), JobObjectAssociateCompletionPortInformation,
                    (&raw const events_info).cast(), size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32) == 0
            {
                return Err(UNAVAILABLE);
            }
            let mut handles = [raw(&child_in), raw(&child_out), raw(&inherited)];
            #[cfg(test)]
            let extra = probe.map(|(ready, deny_commit)| {
                // Keep libtest stdout and stderr separate from the raw worker reply pipe.
                let nul = std::fs::OpenOptions::new().write(true).open("NUL").map_err(|_| UNAVAILABLE)?;
                let nul = duplicate(&nul.into(), 0, true, DUPLICATE_SAME_ACCESS)?;
                let ready = duplicate(ready, 0, true, DUPLICATE_SAME_ACCESS)?;
                Ok::<_, Error>((nul, ready, deny_commit))
            }).transpose()?;
            #[cfg(test)]
            let mut probe_handles = [ptr::null_mut(); 5];
            let mut jobs = [raw(&job)];
            let mut attrs = Attributes::new()?;
            #[cfg(not(test))]
            attrs.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, &mut handles)?;
            #[cfg(test)]
            if let Some((nul, ready, _)) = &extra {
                probe_handles.copy_from_slice(&[handles[0], handles[1], handles[2], raw(nul), raw(ready)]);
                attrs.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, &mut probe_handles)?;
            } else {
                attrs.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, &mut handles)?;
            }
            attrs.set(PROC_THREAD_ATTRIBUTE_JOB_LIST as usize, &mut jobs)?;
            let mut startup: STARTUPINFOEXW = zeroed();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = raw(&child_in);
            startup.StartupInfo.hStdOutput = raw(&child_out);
            // A valid inherited handle that cannot be written avoids a console and keeps
            // diagnostic output out of the binary reply channel.
            startup.StartupInfo.hStdError = raw(&child_in);
            let mut empty_environment = [0u16; 2];
            let environment = empty_environment.as_mut_ptr();
            #[cfg(test)]
            let mut probe_environment;
            #[cfg(test)]
            let environment = if let Some((nul, ready, deny_commit)) = &extra {
                startup.StartupInfo.hStdOutput = raw(nul);
                startup.StartupInfo.hStdError = raw(nul);
                probe_environment = format!(
                    "ASCII_MEDIA_CODEC_PROBE={} {} {} {} {}\0\0",
                    raw(&inherited) as usize, snapshot.view.len, raw(&child_out) as usize,
                    raw(ready) as usize, if *deny_commit { memory_limit } else { 0 },
                ).encode_utf16().collect::<Vec<_>>();
                probe_environment.as_mut_ptr()
            } else {
                environment
            };
            startup.lpAttributeList = attrs.list();
            let mut process: PROCESS_INFORMATION = zeroed();
            if CreateProcessW(exe.as_ptr(), command.as_mut_ptr(), ptr::null(), ptr::null(), 1,
                CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                environment.cast(), cwd.as_ptr(), &startup.StartupInfo,
                &mut process) == 0
            {
                return Err(UNAVAILABLE);
            }
            // Success guarantees a process and primary thread handle owned by the caller.
            let process_handle = OwnedHandle::from_raw_handle(process.hProcess);
            drop(OwnedHandle::from_raw_handle(process.hThread));
            Ok(Self { job: Some(job), process: process_handle, events, input: parent_in, output: parent_out, io_event })
        }
    }

    pub(super) fn request(&mut self, mut request: &[u8], cancel: &CancellationToken) -> Result<(), Error> {
        let pipe = raw(&self.input);
        debug_assert!(request.len() <= PIPE_BYTES as usize);
        while !request.is_empty() {
            let sent = self.transfer(pipe, cancel, |overlapped| {
                // SAFETY: transfer drains the operation before this borrowed slice is released.
                unsafe { WriteFile(pipe, request.as_ptr(), request.len() as u32, ptr::null_mut(), overlapped) }
            })?;
            if sent == 0 {
                return Err(self.failure());
            }
            request = &request[sent..];
        }
        check_cancel(cancel)
    }

    pub(super) fn read(&mut self, mut output: &mut [u8], cancel: &CancellationToken) -> Result<(), Error> {
        let pipe = raw(&self.output);
        while !output.is_empty() {
            let requested = output.len().min(PIPE_BYTES as usize) as u32;
            let received = self.transfer(pipe, cancel, |overlapped| {
                // SAFETY: the output region stays exclusively borrowed through completion.
                unsafe { ReadFile(pipe, output.as_mut_ptr(), requested, ptr::null_mut(), overlapped) }
            })?;
            if received == 0 {
                return Err(self.failure());
            }
            output = &mut output[received..];
        }
        check_cancel(cancel)
    }

    // One operation at a time owns the event and its borrowed I/O buffer.
    fn transfer(
        &mut self,
        pipe: HANDLE,
        cancel: &CancellationToken,
        start: impl FnOnce(*mut OVERLAPPED) -> i32,
    ) -> Result<usize, Error> {
        check_cancel(cancel)?;
        // SAFETY: the OVERLAPPED, event and the caller's slice stay live and immobile until
        // completion, including on the cancellation and wait-error paths below.
        unsafe {
            let mut overlapped: OVERLAPPED = zeroed();
            overlapped.hEvent = raw(&self.io_event);
            if ResetEvent(overlapped.hEvent) == 0 { return Err(UNAVAILABLE); }
            if start(&mut overlapped) == 0 {
                if GetLastError() != ERROR_IO_PENDING { return Err(self.failure()); }
                loop {
                    let wait = WaitForSingleObject(overlapped.hEvent, 5);
                    if wait == WAIT_OBJECT_0 {
                        break;
                    }
                    if wait != WAIT_TIMEOUT || cancel.is_cancelled() {
                        CancelIoEx(pipe, &overlapped);
                        self.terminate();
                        let mut discarded = 0;
                        // A cancel request alone does not release the OVERLAPPED or buffer.
                        // Closing the job also shuts down the private pipe's only peer.
                        GetOverlappedResult(pipe, &overlapped, &mut discarded, 1);
                        check_cancel(cancel)?;
                        return Err(UNAVAILABLE);
                    }
                }
            }
            let mut count = 0;
            if GetOverlappedResult(pipe, &overlapped, &mut count, 0) == 0 {
                return Err(self.failure());
            }
            check_cancel(cancel)?;
            Ok(count as usize)
        }
    }

    fn terminate(&mut self) {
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
        // Hard-limit completion packets are positive evidence only. Windows does not guarantee
        // delivery, so an unobserved hit or other runtime failure is not labeled budget denial.
        for _ in 0..16 {
            let (mut code, mut key, mut data) = (0, 0, ptr::null_mut());
            // SAFETY: output slots are valid and zero timeout prevents blocking.
            if unsafe { GetQueuedCompletionStatus(raw(&self.events), &mut code, &mut key, &mut data, 0) } == 0 {
                break;
            }
            if matches!(code, JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT | JOB_OBJECT_MSG_JOB_MEMORY_LIMIT) {
                return RASTER_LIMIT;
            }
        }
        UNAVAILABLE
    }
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
    fn new() -> Result<Self, Error> {
        let mut bytes = 0usize;
        // SAFETY: a null list queries the exact storage required by the opaque OS structure.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut bytes) };
        if bytes == 0 { return Err(UNAVAILABLE); }
        let words = bytes.div_ceil(size_of::<usize>());
        let mut storage = Vec::new();
        storage.try_reserve_exact(words).map_err(|_| Error::AllocationFailed)?;
        storage.resize(words, 0);
        // SAFETY: the backing is sufficiently aligned, zeroed, and sized for the list.
        if unsafe { InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 2, 0, &mut bytes) } == 0 {
            return Err(UNAVAILABLE);
        }
        Ok(Self(storage))
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST { self.0.as_mut_ptr().cast() }

    // The caller declares values before the attribute list and keeps them alive until deletion.
    unsafe fn set<const N: usize>(&mut self, attribute: usize, value: &mut [HANDLE; N]) -> Result<(), Error> {
        // SAFETY: the list is initialized; `value` supplies the exact fixed-size HANDLE array.
        if unsafe { UpdateProcThreadAttribute(self.list(), 0, attribute, value.as_mut_ptr().cast(),
            size_of::<[HANDLE; N]>(), ptr::null_mut(), ptr::null_mut()) } == 0 {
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

fn worker_pipe(access: u32, client_access: u32) -> Result<(OwnedHandle, OwnedHandle), Error> {
    let mut nonce = [0u8; 16];
    // SAFETY: this is a stack buffer of the exact advertised size.
    if unsafe { BCryptGenRandom(ptr::null_mut(), nonce.as_mut_ptr(), nonce.len() as u32,
        BCRYPT_USE_SYSTEM_PREFERRED_RNG) } < 0 {
        return Err(UNAVAILABLE);
    }
    let name = format!(r"\\.\pipe\asciiwall-video-{:032x}", u128::from_le_bytes(nonce));
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    // SAFETY: fresh, local single-instance pipe. The sole connected client is opened before
    // any handle inheritance. A conflicting connection makes this launch fail closed.
    unsafe {
        let (out, input) = if access == PIPE_ACCESS_INBOUND { (0, PIPE_BYTES) } else { (PIPE_BYTES, 0) };
        let parent = own(CreateNamedPipeW(wide.as_ptr(),
            access | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS, 1, out, input, 0, ptr::null()))?;
        let child = own(CreateFileW(wide.as_ptr(), client_access, 0, ptr::null(),
            OPEN_EXISTING, 0, ptr::null_mut()))?;
        Ok((parent, duplicate(&child, 0, true, DUPLICATE_SAME_ACCESS)?))
    }
}

fn duplicate(source: &OwnedHandle, access: u32, inherit: bool, options: u32) -> Result<OwnedHandle, Error> {
    duplicate_raw(raw(source), access, inherit, options)
}

#[cfg(test)]
pub(super) fn duplicate_probe_handle(source: usize) -> Result<OwnedHandle, Error> {
    duplicate_raw(source as HANDLE, 0, false, DUPLICATE_SAME_ACCESS)
}

fn duplicate_raw(source: HANDLE, access: u32, inherit: bool, options: u32) -> Result<OwnedHandle, Error> {
    let mut duplicate = ptr::null_mut();
    // SAFETY: the OS validates the source; only this code owns the returned duplicate.
    unsafe {
        let this_process = GetCurrentProcess();
        if DuplicateHandle(this_process, source, this_process, &mut duplicate, access,
            i32::from(inherit), options) == 0 {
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

fn raw(handle: &OwnedHandle) -> HANDLE { handle.as_raw_handle() }
