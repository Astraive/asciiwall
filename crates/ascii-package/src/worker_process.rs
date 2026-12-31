//! A [`ResourceWorker`] that validates each staged resource in a separate, restricted worker
//! process (PKG-007 over the SEC-005 restricted-runner design).
//!
//! The controller never decodes. For every resource the orchestrator asks about,
//! [`ProcessResourceWorker`] starts one short-lived worker process, writes one request frame
//! ([`crate::worker_protocol`]) to its standard input and reads one bounded reply from its
//! standard output. The worker executable (`ascii-resource-worker`) runs the bounded
//! [`crate::InProcessDecoder`] inside that process and never opens a file.
//!
//! On Windows the process is started by [`WorkerSandbox::AppContainer`]:
//!
//! * an AppContainer token with **no** capabilities (no `internetClient`, no
//!   `privateNetworkClientServer`, no file-system or device capability). It uses the SEC-005
//!   media-worker profile; the profile is provisioned (with no capabilities) only when the
//!   first launch reports it missing;
//! * a Job Object with kill-on-close, a single active process, per-process and per-job
//!   committed-memory limits, a per-process CPU-time limit, die-on-unhandled-exception and
//!   every UI restriction (desktop, clipboard, global atoms, USER handles, system parameters,
//!   display settings, exit windows);
//! * `PROCESS_CREATION_CHILD_PROCESS_RESTRICTED`, an explicit two-handle inheritance list
//!   (the two pipe ends), a minimal environment and the system directory as working directory.
//!
//! Every call is bounded by a wall-clock timeout and the request's cancel token; on either the
//! job is terminated. Output is read without blocking (`PeekNamedPipe`) and capped, so a
//! worker cannot stall or flood the controller. A crash, timeout or malformed reply becomes a
//! typed [`WorkerFailure`] and the orchestrator re-validates every successful reply.
//!
//! [`ResourceWorker::isolation`] is derived from recorded native [`ConfinementEvidence`] for
//! the sandbox in use, never from the launch configuration alone: until every confinement
//! check of the tuple is recorded as contained the worker reports reduced isolation, and
//! untrusted community input stays refused. Other platforms use a plain child process
//! ([`WorkerSandbox::ChildProcess`]), which isolates crashes and hangs but claims no
//! confinement (macOS/Linux confinement is deferred).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ascii_media::{CheckOutcome, ConfinementEvidence};

use crate::worker_protocol::{MAX_WORKER_REPLY_BYTES, decode_reply, encode_request_header};
use crate::{
    CancelToken, IsolationState, ResourceWorker, WorkerFailure, WorkerReply, WorkerRequest,
};

/// File name of the worker executable shipped next to the application binaries.
pub const RESOURCE_WORKER_EXE: &str = if cfg!(windows) {
    "ascii-resource-worker.exe"
} else {
    "ascii-resource-worker"
};

/// AppContainer of the resource worker. It is the profile of the SEC-005 media worker: both
/// are capability-free decoder processes for approved media bytes, so they share one trust
/// class and one profile instead of registering a second one.
#[cfg(windows)]
pub const RESOURCE_WORKER_APP_CONTAINER: &str = "astraive.asciiwall.mediaworker";

/// How the worker process is started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerSandbox {
    /// Windows AppContainer with no capabilities inside a restrictive Job Object.
    AppContainer,
    /// A plain child process: crash and hang isolation only, no confinement claim.
    ChildProcess,
}

impl WorkerSandbox {
    /// The strongest sandbox this platform implements.
    #[must_use]
    pub const fn platform_default() -> Self {
        if cfg!(windows) {
            Self::AppContainer
        } else {
            Self::ChildProcess
        }
    }
}

/// Configuration of a [`ProcessResourceWorker`].
#[derive(Clone, Debug)]
pub struct ProcessWorkerConfig {
    /// The worker executable. It must be a regular file (no link or reparse point).
    pub executable: PathBuf,
    /// Extra arguments (test probes only; the production worker takes none).
    pub arguments: Vec<OsString>,
    pub sandbox: WorkerSandbox,
    /// Recorded native confinement evidence for this sandbox on this host tuple.
    pub evidence: ConfinementEvidence,
    /// Committed-memory limit of the worker process.
    pub memory_limit_bytes: u64,
    /// User-mode CPU time before the job terminates the worker.
    pub cpu_time_limit: Duration,
    /// Wall-clock limit of one call, enforced by the controller.
    pub wall_timeout: Duration,
}

impl ProcessWorkerConfig {
    /// Defaults for `executable`: the platform sandbox, no recorded evidence, 1 GiB of
    /// committed memory, 20 s of CPU and a 30 s wall clock per resource.
    #[must_use]
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            arguments: Vec::new(),
            sandbox: WorkerSandbox::platform_default(),
            evidence: ConfinementEvidence::not_run(),
            memory_limit_bytes: 1024 * 1024 * 1024,
            cpu_time_limit: Duration::from_secs(20),
            wall_timeout: Duration::from_secs(30),
        }
    }
}

/// A resource validator that runs every decode in a separate restricted worker process.
#[derive(Clone, Debug)]
pub struct ProcessResourceWorker {
    config: ProcessWorkerConfig,
}

impl ProcessResourceWorker {
    #[must_use]
    pub const fn new(config: ProcessWorkerConfig) -> Self {
        Self { config }
    }

    /// The worker executable shipped beside the running binary, with platform defaults, or
    /// `None` when it is absent or is not a regular file.
    #[must_use]
    pub fn beside_current_exe() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let path = exe.parent()?.join(RESOURCE_WORKER_EXE);
        regular_file(&path).then(|| Self::new(ProcessWorkerConfig::new(path)))
    }

    #[must_use]
    pub const fn config(&self) -> &ProcessWorkerConfig {
        &self.config
    }

    /// Runs the configured worker with `input` on its standard input and returns its exit
    /// status and bounded standard output. Used by [`ResourceWorker::validate`] and by the
    /// confinement probes, so both observe the exact same launch.
    ///
    /// # Errors
    ///
    /// [`RunError`] when the worker cannot be started, overruns its limits or is cancelled.
    pub fn run(&self, input: &[&[u8]], cancel: &CancelToken) -> Result<RunOutput, RunError> {
        if !regular_file(&self.config.executable) {
            return Err(RunError::Launch);
        }
        match self.config.sandbox {
            #[cfg(windows)]
            WorkerSandbox::AppContainer => windows::run(&self.config, true, input, cancel),
            #[cfg(not(windows))]
            WorkerSandbox::AppContainer => Err(RunError::Launch),
            #[cfg(windows)]
            WorkerSandbox::ChildProcess => windows::run(&self.config, false, input, cancel),
            #[cfg(not(windows))]
            WorkerSandbox::ChildProcess => portable::run(&self.config, input, cancel),
        }
    }
}

/// The resource validator front ends use for imports: the restricted worker process shipped
/// beside the running binary when it is present, otherwise the bounded in-process decoders
/// (which report reduced isolation and therefore admit trusted local input only).
#[must_use]
pub fn default_resource_worker() -> Arc<dyn ResourceWorker> {
    match ProcessResourceWorker::beside_current_exe() {
        Some(worker) => Arc::new(worker),
        None => Arc::new(crate::InProcessDecoder::new()),
    }
}

fn regular_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    meta.is_file()
}

/// What a finished worker produced.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunOutput {
    /// Process exit code (on Windows the raw `DWORD`, for example `0xC0000005`).
    pub exit_code: u32,
    /// Standard output, at most [`MAX_WORKER_REPLY_BYTES`] plus a small probe allowance.
    pub stdout: Vec<u8>,
}

/// Why a worker run did not finish normally.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunError {
    /// The executable is missing, is not a regular file, or the worker could not run.
    Launch,
    /// The restricted Windows launch failed. The operation and code are path-free.
    WindowsLaunch { operation: &'static str, code: i32 },
    /// The wall-clock limit expired; the worker was terminated.
    TimedOut,
    /// The caller cancelled; the worker was terminated.
    Cancelled,
    /// The worker wrote more than the reply limit; it was terminated.
    OutputTooLarge,
}

/// Output limit of one run: a typed reply, or a short probe report.
const MAX_RUN_OUTPUT: usize = 4096;

impl ResourceWorker for ProcessResourceWorker {
    fn isolation(&self) -> IsolationState {
        match self.config.sandbox {
            WorkerSandbox::AppContainer if cfg!(windows) => self.config.evidence.isolation_state(),
            // A plain child process proves no confinement, whatever evidence is attached.
            _ => {
                if self
                    .config
                    .evidence
                    .unproven()
                    .any(|(_, outcome)| outcome == CheckOutcome::Escaped)
                {
                    IsolationState::TrustedInputOnly
                } else {
                    IsolationState::ReducedIsolation
                }
            }
        }
    }

    fn validate(&self, request: &WorkerRequest) -> Result<WorkerReply, WorkerFailure> {
        // Content no worker decodes (for example WebM without the FFmpeg worker) never
        // starts a process.
        let header = encode_request_header(request).map_err(|_| WorkerFailure::Unavailable)?;
        match self.run(&[&header, &request.bytes], &request.cancel) {
            Ok(output) => {
                if output.stdout.len() > MAX_WORKER_REPLY_BYTES {
                    return Err(WorkerFailure::MalformedReply);
                }
                match decode_reply(&output.stdout) {
                    Ok(reply) if output.exit_code == 0 => reply,
                    // A typed reply from a process that then failed is not trusted.
                    Ok(_) => Err(WorkerFailure::Crashed),
                    Err(_) if output.exit_code == 0 => Err(WorkerFailure::MalformedReply),
                    Err(_) if output.stdout.is_empty() => Err(WorkerFailure::Crashed),
                    Err(_) => Err(WorkerFailure::MalformedReply),
                }
            }
            Err(RunError::TimedOut | RunError::Cancelled) => Err(WorkerFailure::TimedOut),
            Err(RunError::OutputTooLarge) => Err(WorkerFailure::MalformedReply),
            Err(RunError::Launch | RunError::WindowsLaunch { .. }) => {
                Err(WorkerFailure::Unavailable)
            }
        }
    }
}

#[cfg(not(windows))]
mod portable {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Instant;

    use super::{MAX_RUN_OUTPUT, ProcessWorkerConfig, RunError, RunOutput};
    use crate::CancelToken;

    pub(super) fn run(
        config: &ProcessWorkerConfig,
        input: &[&[u8]],
        cancel: &CancelToken,
    ) -> Result<RunOutput, RunError> {
        let mut child = Command::new(&config.executable)
            .args(&config.arguments)
            .env_clear()
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| RunError::Launch)?;
        let mut stdin = child.stdin.take().ok_or(RunError::Launch)?;
        let mut stdout = child.stdout.take().ok_or(RunError::Launch)?;
        let payload: Vec<u8> = input.concat();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&payload);
        });
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let result = (&mut stdout)
                .take(MAX_RUN_OUTPUT as u64 + 1)
                .read_to_end(&mut out)
                .map(|_| out);
            let _ = sender.send(result);
        });
        let deadline = Instant::now() + config.wall_timeout;
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|_| RunError::Launch)? {
                break status;
            }
            let stop = if cancel.is_cancelled() {
                Some(RunError::Cancelled)
            } else if Instant::now() >= deadline {
                Some(RunError::TimedOut)
            } else {
                None
            };
            if let Some(error) = stop {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let stdout = receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        if stdout.len() > MAX_RUN_OUTPUT {
            return Err(RunError::OutputTooLarge);
        }
        let exit_code = status.code().map_or(u32::MAX, |code| code as u32);
        Ok(RunOutput { exit_code, stdout })
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::Write;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::{null, null_mut};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, PoisonError};
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Isolation::{
        CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
    };
    use windows_sys::Win32::Security::{FreeSid, PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::IO::CancelSynchronousIo;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOB_OBJECT_LIMIT_PROCESS_TIME, JOB_OBJECT_UILIMIT_DESKTOP,
        JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
        JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES,
        JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
        JOB_OBJECT_UILIMIT_WRITECLIPBOARD, JOBOBJECT_BASIC_UI_RESTRICTIONS,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicUIRestrictions,
        JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, ResumeThread,
        STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
    };
    use windows_sys::Win32::System::WindowsProgramming::PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;

    use super::{
        MAX_RUN_OUTPUT, ProcessWorkerConfig, RESOURCE_WORKER_APP_CONTAINER, RunError, RunOutput,
    };
    use crate::CancelToken;

    /// Serializes the window in which this module's pipe ends are inheritable, so two
    /// concurrent worker launches never inherit each other's pipes.
    static LAUNCH: Mutex<()> = Mutex::new(());
    const WRITE_CHUNK: usize = 64 * 1024;

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn launch_error(operation: &'static str) -> RunError {
        // Capture the error before closing handles, restoring flags, or terminating the child.
        RunError::WindowsLaunch {
            operation,
            code: std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
        }
    }

    fn owned(handle: HANDLE) -> Result<OwnedHandle, RunError> {
        if handle.is_null() || handle as isize == -1 {
            return Err(RunError::Launch);
        }
        // SAFETY: the handle was just returned by a successful Win32 call and is owned here.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    struct Sid(PSID);

    impl Sid {
        fn derive(name: &str) -> Result<Self, RunError> {
            let name = wide(OsStr::new(name));
            let mut sid: PSID = null_mut();
            // SAFETY: the name is NUL-terminated and outlives the call; the output is writable.
            // Deriving computes the SID only; no AppContainer profile or registry key is made.
            let result =
                unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
            if result < 0 || sid.is_null() {
                return Err(RunError::WindowsLaunch {
                    operation: "DeriveAppContainerSidFromAppContainerName",
                    code: result,
                });
            }
            Ok(Self(sid))
        }
    }

    /// Registers the capability-free AppContainer profile (same strings as the SEC-005 media
    /// worker). Called only after a launch reported the profile missing.
    fn provision_profile() -> Result<(), RunError> {
        const HRESULT_ALREADY_EXISTS: i32 = 0x8007_00b7_u32 as i32;
        let name = wide(OsStr::new(RESOURCE_WORKER_APP_CONTAINER));
        let display = wide(OsStr::new("AsciiWall media worker"));
        let description = wide(OsStr::new(
            "Restricted decoder process for approved media bytes",
        ));
        let mut sid: PSID = null_mut();
        // SAFETY: NUL-terminated strings outlive the call; no capabilities are requested.
        let result = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                display.as_ptr(),
                description.as_ptr(),
                null(),
                0,
                &mut sid,
            )
        };
        if !sid.is_null() {
            // SAFETY: returned by CreateAppContainerProfile.
            unsafe { FreeSid(sid) };
        }
        if result < 0 && result != HRESULT_ALREADY_EXISTS {
            return Err(RunError::WindowsLaunch {
                operation: "CreateAppContainerProfile",
                code: result,
            });
        }
        Ok(())
    }

    impl Drop for Sid {
        fn drop(&mut self) {
            // SAFETY: allocated by DeriveAppContainerSidFromAppContainerName; released once.
            unsafe { FreeSid(self.0) };
        }
    }

    struct AttributeList(Vec<usize>);

    impl AttributeList {
        fn new(count: u32) -> Result<Self, RunError> {
            let mut size = 0_usize;
            // SAFETY: the documented size query with a null list.
            unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
            if size == 0 {
                return Err(launch_error("InitializeProcThreadAttributeList(size)"));
            }
            let mut storage = vec![0_usize; size.div_ceil(size_of::<usize>())];
            // SAFETY: the buffer is at least `size` bytes and pointer-aligned.
            if unsafe {
                InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), count, 0, &mut size)
            } == 0
            {
                return Err(launch_error("InitializeProcThreadAttributeList(list)"));
            }
            Ok(Self(storage))
        }

        fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.0.as_mut_ptr().cast()
        }

        /// # Safety
        ///
        /// `value` must stay valid and unmoved until the list is dropped.
        unsafe fn set<T>(
            &mut self,
            attribute: u32,
            value: *const T,
            size: usize,
        ) -> Result<(), RunError> {
            // SAFETY: the list was initialized; the caller keeps `value` alive.
            if unsafe {
                UpdateProcThreadAttribute(
                    self.as_ptr(),
                    0,
                    attribute as usize,
                    value.cast(),
                    size,
                    null_mut(),
                    null(),
                )
            } == 0
            {
                return Err(launch_error("UpdateProcThreadAttribute"));
            }
            Ok(())
        }
    }

    impl Drop for AttributeList {
        fn drop(&mut self) {
            // SAFETY: initialized in `new`.
            unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
        }
    }

    fn pipe() -> Result<(OwnedHandle, OwnedHandle), RunError> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 0,
        };
        let (mut read, mut write): (HANDLE, HANDLE) = (null_mut(), null_mut());
        // SAFETY: outputs are writable; the handles are not inheritable until marked so.
        if unsafe { CreatePipe(&mut read, &mut write, &attributes, 0) } == 0 {
            return Err(launch_error("CreatePipe"));
        }
        Ok((owned(read)?, owned(write)?))
    }

    fn set_inherit(handle: &OwnedHandle, inherit: bool) -> Result<(), RunError> {
        let flags = if inherit { HANDLE_FLAG_INHERIT } else { 0 };
        // SAFETY: a live handle owned by this process.
        if unsafe { SetHandleInformation(handle.as_raw_handle(), HANDLE_FLAG_INHERIT, flags) } == 0
        {
            return Err(launch_error("SetHandleInformation"));
        }
        Ok(())
    }

    fn job(config: &ProcessWorkerConfig) -> Result<OwnedHandle, RunError> {
        // SAFETY: an anonymous job with default security.
        let job = owned(unsafe { CreateJobObjectW(null(), null()) })
            .map_err(|_| launch_error("CreateJobObjectW"))?;
        // SAFETY: plain-old-data structure; zero is a valid starting value.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        let memory = usize::try_from(config.memory_limit_bytes).unwrap_or(usize::MAX);
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_JOB_MEMORY
            | JOB_OBJECT_LIMIT_PROCESS_TIME;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.BasicLimitInformation.PerProcessUserTimeLimit =
            i64::try_from(config.cpu_time_limit.as_nanos() / 100).unwrap_or(i64::MAX);
        limits.ProcessMemoryLimit = memory;
        limits.JobMemoryLimit = memory;
        // SAFETY: the structure and size match the information class.
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(launch_error("SetInformationJobObject(limits)"));
        }
        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                | JOB_OBJECT_UILIMIT_EXITWINDOWS
                | JOB_OBJECT_UILIMIT_GLOBALATOMS
                | JOB_OBJECT_UILIMIT_HANDLES
                | JOB_OBJECT_UILIMIT_READCLIPBOARD
                | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
        };
        // SAFETY: as above.
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicUIRestrictions,
                (&raw const ui).cast(),
                size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
            )
        } == 0
        {
            return Err(launch_error("SetInformationJobObject(ui)"));
        }
        Ok(job)
    }

    fn system_directory() -> Result<Vec<u16>, RunError> {
        let mut buffer = vec![0_u16; 260];
        // SAFETY: the buffer length is passed.
        let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        if len == 0 {
            return Err(launch_error("GetSystemDirectoryW"));
        }
        if len >= buffer.len() {
            return Err(RunError::Launch);
        }
        buffer.truncate(len);
        buffer.push(0);
        Ok(buffer)
    }

    struct Child {
        process: OwnedHandle,
        job: OwnedHandle,
        stdin: File,
        stdout: OwnedHandle,
    }

    fn spawn(config: &ProcessWorkerConfig, app_container: bool) -> Result<Child, RunError> {
        let job = job(config)?;
        let (stdin_read, stdin_write) = pipe()?;
        let (stdout_read, stdout_write) = pipe()?;
        let sid = if app_container {
            Some(Sid::derive(RESOURCE_WORKER_APP_CONTAINER)?)
        } else {
            None
        };
        let capabilities = sid.as_ref().map(|sid| SECURITY_CAPABILITIES {
            AppContainerSid: sid.0,
            Capabilities: null_mut(),
            CapabilityCount: 0,
            Reserved: 0,
        });
        let inherited: [HANDLE; 2] = [stdin_read.as_raw_handle(), stdout_write.as_raw_handle()];
        let child_policy: u32 = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;
        let mut attributes = AttributeList::new(3)?;
        // SAFETY: every value outlives `attributes`, which is dropped before they are.
        unsafe {
            attributes.set(
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                inherited.as_ptr(),
                size_of::<[HANDLE; 2]>(),
            )?;
            attributes.set(
                PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
                &raw const child_policy,
                size_of::<u32>(),
            )?;
            if let Some(capabilities) = capabilities.as_ref() {
                attributes.set(
                    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                    std::ptr::from_ref(capabilities),
                    size_of::<SECURITY_CAPABILITIES>(),
                )?;
            }
        }

        let application = wide(config.executable.as_os_str());
        let mut command_line: Vec<u16> = Vec::new();
        command_line.push(u16::from(b'"'));
        command_line.extend(config.executable.as_os_str().encode_wide());
        command_line.push(u16::from(b'"'));
        for argument in &config.arguments {
            command_line.push(u16::from(b' '));
            command_line.push(u16::from(b'"'));
            command_line.extend(
                argument
                    .encode_wide()
                    .filter(|unit| *unit != u16::from(b'"')),
            );
            command_line.push(u16::from(b'"'));
        }
        command_line.push(0);
        // Minimal environment: the loader's `SystemRoot`, plus the per-user folders an
        // AppContainer launch requires and rewrites to the container's own folders.
        let mut environment: Vec<u16> = Vec::new();
        for name in ["LOCALAPPDATA", "SystemRoot", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(name) {
                environment.extend(OsStr::new(name).encode_wide());
                environment.push(u16::from(b'='));
                environment.extend(value.encode_wide());
                environment.push(0);
            }
        }
        environment.push(0);
        environment.push(0);
        let directory = system_directory()?;

        // SAFETY: zero is valid for the plain-old-data startup structure.
        let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = stdin_read.as_raw_handle();
        startup.StartupInfo.hStdOutput = stdout_write.as_raw_handle();
        startup.StartupInfo.hStdError = null_mut();
        startup.lpAttributeList = attributes.as_ptr();
        // SAFETY: zero is valid for the output structure.
        let mut information: PROCESS_INFORMATION = unsafe { zeroed() };

        let mut create = || -> Result<(), RunError> {
            let _launch = LAUNCH.lock().unwrap_or_else(PoisonError::into_inner);
            set_inherit(&stdin_read, true)?;
            set_inherit(&stdout_write, true)?;
            // SAFETY: all strings are NUL-terminated (the environment double-NUL-terminated)
            // and outlive the call; the attribute list holds only the two pipe ends.
            let created = unsafe {
                CreateProcessW(
                    application.as_ptr(),
                    command_line.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    EXTENDED_STARTUPINFO_PRESENT
                        | CREATE_SUSPENDED
                        | CREATE_NO_WINDOW
                        | CREATE_UNICODE_ENVIRONMENT,
                    environment.as_ptr().cast(),
                    directory.as_ptr(),
                    &startup.StartupInfo,
                    &mut information,
                )
            } != 0;
            let result = if created {
                Ok(())
            } else {
                Err(launch_error("CreateProcessW"))
            };
            set_inherit(&stdin_read, false)?;
            set_inherit(&stdout_write, false)?;
            result
        };
        match create() {
            // An AppContainer launch reports a missing profile as "file not found": provision
            // the capability-free profile once and retry.
            Err(RunError::WindowsLaunch {
                operation: "CreateProcessW",
                code,
            }) if app_container && code == ERROR_FILE_NOT_FOUND as i32 => {
                provision_profile()?;
                create()?;
            }
            result => result?,
        }
        drop(attributes);
        let process = owned(information.hProcess)?;
        let thread = owned(information.hThread)?;
        // SAFETY: live handles; the suspended process has run no code yet.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
            let error = launch_error("AssignProcessToJobObject");
            // SAFETY: terminating our own suspended child.
            unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(process.as_raw_handle(), 1)
            };
            return Err(error);
        }
        // SAFETY: the primary thread of our suspended child.
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            let error = launch_error("ResumeThread");
            // SAFETY: our job.
            unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
            return Err(error);
        }
        drop(thread);
        // The child holds its own copies; close ours so EOF and broken-pipe propagate.
        drop(stdin_read);
        drop(stdout_write);
        Ok(Child {
            process,
            job,
            stdin: File::from(stdin_write),
            stdout: stdout_read,
        })
    }

    /// Reads whatever is available on the pipe without blocking. Returns `false` when the
    /// output limit was exceeded.
    fn drain(pipe: &OwnedHandle, out: &mut Vec<u8>) -> bool {
        loop {
            let mut available = 0_u32;
            // SAFETY: a live pipe handle; only the byte count is requested.
            let peeked = unsafe {
                PeekNamedPipe(
                    pipe.as_raw_handle(),
                    null_mut(),
                    0,
                    null_mut(),
                    &mut available,
                    null_mut(),
                )
            };
            if peeked == 0 || available == 0 {
                return true;
            }
            let room = MAX_RUN_OUTPUT + 1 - out.len().min(MAX_RUN_OUTPUT + 1);
            if room == 0 {
                return false;
            }
            let want = (available as usize).min(room).min(4096);
            let mut buffer = vec![0_u8; want];
            let mut read = 0_u32;
            // SAFETY: at most `want` bytes are available, so the read does not block.
            let ok = unsafe {
                ReadFile(
                    pipe.as_raw_handle(),
                    buffer.as_mut_ptr(),
                    want as u32,
                    &mut read,
                    null_mut(),
                )
            };
            if ok == 0 || read == 0 {
                return true;
            }
            out.extend_from_slice(&buffer[..read as usize]);
            if out.len() > MAX_RUN_OUTPUT {
                return false;
            }
        }
    }

    pub(super) fn run(
        config: &ProcessWorkerConfig,
        app_container: bool,
        input: &[&[u8]],
        cancel: &CancelToken,
    ) -> Result<RunOutput, RunError> {
        let Child {
            process,
            job,
            mut stdin,
            stdout,
        } = spawn(config, app_container)?;
        let payload: Vec<Vec<u8>> = input.iter().map(|part| part.to_vec()).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let writer_stop = Arc::clone(&stop);
        let writer = std::thread::Builder::new()
            .name("resource-worker-stdin".into())
            .spawn(move || {
                for part in &payload {
                    for chunk in part.chunks(WRITE_CHUNK) {
                        if writer_stop.load(Ordering::Acquire) || stdin.write_all(chunk).is_err() {
                            return;
                        }
                    }
                }
                // Dropping `stdin` closes the pipe: the worker sees end of input.
            })
            .map_err(|_| {
                // SAFETY: our job.
                unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
                RunError::Launch
            })?;

        let deadline = Instant::now() + config.wall_timeout;
        let mut out = Vec::new();
        let mut failure = None;
        loop {
            // SAFETY: our live process handle.
            let waited = unsafe { WaitForSingleObject(process.as_raw_handle(), 5) };
            if !drain(&stdout, &mut out) {
                failure = Some(RunError::OutputTooLarge);
            } else if waited == WAIT_OBJECT_0 {
                break;
            } else if cancel.is_cancelled() {
                failure = Some(RunError::Cancelled);
            } else if Instant::now() >= deadline {
                failure = Some(RunError::TimedOut);
            }
            if failure.is_some() {
                break;
            }
        }
        if failure.is_some() {
            // SAFETY: our job; kill-on-close would also do this when `job` drops.
            unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
        }
        // Unblock a writer stuck on a full pipe, then wait for it.
        stop.store(true, Ordering::Release);
        if !writer.is_finished() {
            // SAFETY: the writer thread handle is valid while the JoinHandle lives.
            unsafe { CancelSynchronousIo(writer.as_raw_handle()) };
        }
        let _ = writer.join();
        if let Some(error) = failure {
            return Err(error);
        }
        if !drain(&stdout, &mut out) {
            return Err(RunError::OutputTooLarge);
        }
        let mut exit_code = 0_u32;
        // SAFETY: the process has exited; the output is writable.
        if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut exit_code) } == 0 {
            return Err(RunError::Launch);
        }
        drop(job);
        Ok(RunOutput {
            exit_code,
            stdout: out,
        })
    }
}
