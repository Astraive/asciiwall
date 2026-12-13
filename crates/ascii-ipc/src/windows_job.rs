use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Duration;

use ascii_core::AssignmentId;
use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetProcessId, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
    STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};

use crate::Error;
use crate::peer::{owned, require};

const MAX_COMMAND_UNITS: usize = 32_767;

/// An owned native process tree. The job handle is unnamed, non-inherited and never exported.
/// Even forced controller death closes the last job handle and Windows terminates the child tree.
/// This is process cleanup, not a guarantee that an arbitrary shell or static-wallpaper mutation
/// can be undone; the real host must own its HWNDs and handle graceful detach itself.
pub struct OwnedHost {
    // Drop closes the job before the process handle. Keep those handles private.
    job: OwnedHandle,
    process: OwnedHandle,
    assignment: AssignmentId,
}

impl OwnedHost {
    /// Starts only a controller-selected first-party binary. Never pass package-controlled paths or
    /// arguments. Windows 10+ assigns the job during creation; no unowned suspend/attach gap exists.
    pub fn spawn(
        assignment: AssignmentId,
        executable: &Path,
        args: &[OsString],
    ) -> Result<Self, Error> {
        Self::spawn_inner(assignment, executable, args, None)
    }

    pub(crate) fn spawn_inheriting(
        assignment: AssignmentId,
        executable: &Path,
        args: &[OsString],
        argument: &OsStr,
        inherited: &OwnedHandle,
    ) -> Result<Self, Error> {
        Self::spawn_inner(assignment, executable, args, Some((argument, inherited)))
    }

    fn spawn_inner(
        assignment: AssignmentId,
        executable: &Path,
        args: &[OsString],
        bootstrap: Option<(&OsStr, &OwnedHandle)>,
    ) -> Result<Self, Error> {
        if !executable.is_absolute()
            || executable
                .extension()
                .is_none_or(|ext| !ext.eq_ignore_ascii_case("exe"))
        {
            return Err(Error::InvalidExecutable);
        }
        let executable_wide: Vec<_> = executable
            .as_os_str()
            .encode_wide()
            .take(MAX_COMMAND_UNITS)
            .collect();
        if executable_wide.len() == MAX_COMMAND_UNITS
            || executable_wide.contains(&0)
            || executable_wide.contains(&34)
        {
            return Err(Error::InvalidExecutable);
        }
        let mut application = executable_wide;
        let mut command = Vec::new();
        append_arg(&mut command, application.iter().copied())?;
        for arg in args {
            command.push(32);
            append_arg(&mut command, arg.encode_wide())?;
        }
        if let Some((argument, _)) = bootstrap {
            command.push(32);
            append_arg(&mut command, argument.encode_wide())?;
        }
        command.push(0);
        application.push(0);

        // SAFETY: Creates an unnamed, non-inheritable job with default process-token security.
        let job = owned(unsafe { CreateJobObjectW(null(), null()) })?;
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation:
                windows_sys::Win32::System::JobObjects::JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
            ..Default::default()
        };
        // SAFETY: The job is exclusively owned and the correctly typed information block is live.
        require(unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        })?;
        let job_handles = [job.as_raw_handle()];
        let inherited_handles = bootstrap.map(|(_, handle)| [handle.as_raw_handle()]);
        let attributes = Attributes::for_job(&job_handles, inherited_handles.as_ref())?;
        let startup = STARTUPINFOEXW {
            StartupInfo: windows_sys::Win32::System::Threading::STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                ..Default::default()
            },
            lpAttributeList: attributes.raw(),
        };
        let mut result = PROCESS_INFORMATION::default();
        // SAFETY: All pointers and the referenced attribute value live until CreateProcessW
        // returns. Application is explicit and arguments never go through a command shell;
        // the process enters its job before its first execution. When enabled, Windows inherits
        // only the expressly listed query/wait handle, not every inheritable parent handle.
        require(unsafe {
            CreateProcessW(
                application.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                i32::from(bootstrap.is_some()),
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
                null(),
                null(),
                &startup.StartupInfo,
                &mut result,
            )
        })?;
        let process = owned(result.hProcess)?;
        drop(owned(result.hThread)?);
        Ok(Self {
            job,
            process,
            assignment,
        })
    }

    pub(crate) fn process_handle(&self) -> BorrowedHandle<'_> {
        self.process.as_handle()
    }

    #[cfg(test)]
    pub(crate) fn retain_job_for_fixture(&self) -> Result<OwnedHandle, Error> {
        Ok(self.job.try_clone()?)
    }

    #[must_use]
    pub fn assignment(&self) -> AssignmentId {
        self.assignment
    }

    /// Diagnostic PID only; operations act on the original kernel handles, never on this number.
    #[must_use]
    pub fn process_id(&self) -> u32 {
        // SAFETY: This is the live handle from CreateProcessW, valid even if the child has exited.
        unsafe { GetProcessId(self.process.as_raw_handle()) }
    }

    pub fn wait(&self, timeout: Duration) -> Result<bool, Error> {
        wait_process(&self.process, timeout)
    }

    pub(crate) fn close_job(self) -> OwnedHandle {
        let Self { job, process, .. } = self;
        // Start kill-on-close before waiting. The original process handle pins the child
        // throughout the wait, even though the job handle (and its authority) is gone.
        drop(job);
        process
    }

    /// Force-stops this assignment's owned tree when graceful detach did not finish.
    pub fn terminate(&self) -> Result<(), Error> {
        // SAFETY: We own this one private job; no process IDs or externally owned job are accepted.
        require(unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) })
    }
}

pub(crate) fn wait_process(process: &OwnedHandle, timeout: Duration) -> Result<bool, Error> {
    let timeout_ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: The original owned child handle grants synchronize access and outlives the wait.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), timeout_ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error().into()),
    }
}

fn append_arg(command: &mut Vec<u16>, arg: impl Iterator<Item = u16>) -> Result<(), Error> {
    // Quote for CommandLineToArgvW/MSVC argument parsing. Doubling trailing backslashes prevents
    // them from escaping the closing quote. Bound the UTF-16 command while it is constructed.
    command.push(34);
    let mut slashes = 0;
    for unit in arg {
        if unit == 0 || command.len() + slashes >= MAX_COMMAND_UNITS - 2 {
            return Err(Error::InvalidExecutable);
        }
        if unit == 92 {
            slashes += 1;
            continue;
        }
        let escaped = if unit == 34 { 2 * slashes + 1 } else { slashes };
        if command.len() + escaped >= MAX_COMMAND_UNITS - 3 {
            return Err(Error::InvalidExecutable);
        }
        command.resize(command.len() + escaped, 92);
        slashes = 0;
        command.push(unit);
    }
    if command.len() + 2 * slashes >= MAX_COMMAND_UNITS - 1 {
        return Err(Error::InvalidExecutable);
    }
    command.resize(command.len() + 2 * slashes, 92);
    command.push(34);
    Ok(())
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn for_job(handles: &[HANDLE; 1], inherited: Option<&[HANDLE; 1]>) -> Result<Self, Error> {
        let count = 1 + u32::from(inherited.is_some());
        let mut bytes = 0;
        // SAFETY: The null list asks only for the required buffer size.
        let status = unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut bytes) };
        let error = io::Error::last_os_error();
        if status != 0
            || error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
            || bytes == 0
        {
            return Err(error.into());
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        // SAFETY: The aligned block has the required size and stays fixed after initialization.
        require(unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), count, 0, &mut bytes)
        })?;
        let attributes = Self(storage);
        attributes.insert(PROC_THREAD_ATTRIBUTE_JOB_LIST as usize, handles)?;
        if let Some(inherited) = inherited {
            attributes.insert(PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, inherited)?;
        }
        Ok(attributes)
    }

    fn insert(&self, attribute: usize, handles: &[HANDLE; 1]) -> Result<(), Error> {
        // SAFETY: Caller's arrays and handles outlive the attribute list. The list always
        // specifies a correctly typed Win32 process-creation attribute and one handle.
        require(unsafe {
            UpdateProcThreadAttribute(
                self.raw(),
                0,
                attribute,
                handles.as_ptr().cast(),
                size_of_val(handles),
                null_mut(),
                null(),
            )
        })
    }

    fn raw(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_ptr().cast_mut().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: Attribute list was initialized once and has not been deleted or moved in memory.
        unsafe { DeleteProcThreadAttributeList(self.raw()) };
    }
}
