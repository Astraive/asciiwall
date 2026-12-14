use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{NonNull, null_mut};

use windows_sys::Win32::Foundation::{
    DuplicateHandle, ERROR_ALREADY_EXISTS, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    SetHandleInformation,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Threading::{
    AddIntegrityLabelToBoundaryDescriptor, AddSIDToBoundaryDescriptor, ClosePrivateNamespace,
    CreateBoundaryDescriptorW, CreatePrivateNamespaceW, DeleteBoundaryDescriptor,
    GetCurrentProcess, PRIVATE_NAMESPACE_FLAG_DESTROY, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::Error;
use crate::peer::{ControllerProcess, Local, Principal, owned, require};

pub(crate) const BOOTSTRAP_PREFIX: &str = "asciiwall-controller-v1:";

/// A route and a process handle supplied by a trusted launcher. The route is not a credential:
/// clients verify the OS pipe server against this exact live process before writing a hello.
/// There is intentionally no constructor that looks up a PID or reads public discovery state;
/// [`Self::discover`] pins the kernel-reported pipe server and checks its principal and image.
pub struct ControllerRendezvous {
    route: String,
    owner: ControllerProcess,
}

impl ControllerRendezvous {
    /// `controller` must be the trusted launcher's actual controller process handle, granting
    /// query-limited-information and synchronize access. Do not open a PID from a file or request.
    pub fn from_launcher(route: &str, controller: OwnedHandle) -> Result<Self, Error> {
        validate_route(route)?;
        Ok(Self {
            route: route.into(),
            owner: ControllerProcess::from_handle(controller)?,
        })
    }

    /// Takes the bootstrap argument and associated inherited handle from [`crate::ControllerPipe::spawn_host`].
    /// The inherited handle is immediately made non-inheritable for subsequent child launches.
    ///
    /// # Safety
    /// Call only once on the original argument from a trusted controller at host startup. Its
    /// handle must be the unclaimed, live handle inherited by that launch into this process. Do
    /// not pass arbitrary command-line, IPC, or package data, or take an already owned handle.
    pub unsafe fn from_inherited_argument(argument: &str) -> Result<Self, Error> {
        let (route, number) = argument
            .strip_prefix(BOOTSTRAP_PREFIX)
            .and_then(|argument| argument.split_once(':'))
            .ok_or(Error::InvalidEndpoint)?;
        validate_route(route)?;
        if number.is_empty() || number.len() > size_of::<usize>() * 2 {
            return Err(Error::InvalidEndpoint);
        }
        let raw = usize::from_str_radix(number, 16).map_err(|_| Error::InvalidEndpoint)? as HANDLE;
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return Err(Error::InvalidEndpoint);
        }
        // SAFETY: Caller guarantees this is the one live inherited handle, not a wire value.
        let handle = owned(raw)?;
        // SAFETY: The inherited handle is locally owned and not used by another thread at startup.
        require(unsafe { SetHandleInformation(raw, HANDLE_FLAG_INHERIT, 0) })?;
        Self::from_launcher(route, handle)
    }

    /// A route from the trusted discovery authority with the server process it already pinned
    /// and verified. Only [`Self::discover`] constructs this.
    pub(crate) fn from_pinned(route: &str, owner: ControllerProcess) -> Result<Self, Error> {
        validate_route(route)?;
        owner.ensure_alive()?;
        Ok(Self {
            route: route.into(),
            owner,
        })
    }

    pub(crate) fn route(&self) -> &str {
        &self.route
    }

    pub(crate) fn owner(&self) -> &ControllerProcess {
        &self.owner
    }
}

fn validate_route(route: &str) -> Result<(), Error> {
    if route.len() != 32
        || !route
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(Error::InvalidEndpoint);
    }
    Ok(())
}

pub(crate) fn current_controller_handle(inheritable: bool) -> Result<OwnedHandle, Error> {
    let mut handle = null_mut();
    // SAFETY: Win32 supports duplicating the current process pseudo-handle as a real handle.
    // No handle in another process is read or modified. Give the duplicate only query and wait.
    require(unsafe {
        let current = GetCurrentProcess();
        DuplicateHandle(
            current,
            current,
            current,
            &mut handle,
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
            i32::from(inheritable),
            0,
        )
    })?;
    owned(handle)
}

pub(crate) fn bootstrap_argument(route: &str, handle: &OwnedHandle) -> String {
    format!(
        "{BOOTSTRAP_PREFIX}{route}:{:x}",
        handle.as_raw_handle() as usize
    )
}

/// Ownership of a freshly created kernel namespace, not merely a named object opened by a caller.
pub(crate) struct Election(NonNull<std::ffi::c_void>);

// SAFETY: A namespace handle belongs to the process, not its creating thread. There is one owner
// and no shared access; transfer may only change which thread performs final namespace closure.
unsafe impl Send for Election {}

impl Election {
    pub(crate) fn claim(principal: &Principal, application: &str) -> Result<Self, Error> {
        let name = wide(&principal.election_name(application));
        // SAFETY: NUL-terminated local name; flags are zero and the returned descriptor is owned.
        let raw = unsafe { CreateBoundaryDescriptorW(name.as_ptr(), 0) };
        if raw.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let mut boundary = Boundary(raw);
        let user = sid(principal.user_sid())?;
        let logon = sid(&principal.logon_sid)?;
        let integrity = sid(principal.integrity_sid())?;
        // SAFETY: SID allocations are live. Each add may replace the boundary pointer; always
        // keep the current value for the next addition and for DeleteBoundaryDescriptor.
        require(unsafe { AddSIDToBoundaryDescriptor(&mut boundary.0, user.0.as_ptr()) })?;
        require(unsafe { AddSIDToBoundaryDescriptor(&mut boundary.0, logon.0.as_ptr()) })?;
        require(unsafe {
            AddIntegrityLabelToBoundaryDescriptor(&mut boundary.0, integrity.0.as_ptr())
        })?;
        // Even if Win32 does not check the boundary on open, there is no public namespace
        // open path. OWNER RIGHTS removes implicit WRITE_DAC; the creator uses its original
        // new-namespace handle rather than acquiring object-management access through the DACL.
        let sddl = wide(&format!(
            "D:P(A;;RC;;;OW)S:(ML;;NRNWNX;;;{})",
            principal.integrity_sid()
        ));
        let mut descriptor = null_mut();
        // SAFETY: NUL-terminated SDDL and a writable out pointer.
        require(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        let descriptor = Local::new(descriptor)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0.as_ptr(),
            bInheritHandle: 0,
        };
        // SAFETY: The descriptor, name, and boundary are live. CreatePrivateNamespaceW returns
        // a handle only for a new namespace. Do not use OpenPrivateNamespaceW on any error.
        let raw = unsafe { CreatePrivateNamespaceW(&attributes, boundary.0, name.as_ptr()) };
        let Some(handle) = NonNull::new(raw) else {
            let error = io::Error::last_os_error();
            return Err(
                if error.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) {
                    Error::ControllerOccupied
                } else {
                    error.into()
                },
            );
        };
        Ok(Self(handle))
    }
}

impl Drop for Election {
    fn drop(&mut self) {
        // SAFETY: Only a successful create constructs this owner. Never destroy an observed,
        // opened, or precreated namespace. The pipe is closed before this guard is released.
        unsafe { ClosePrivateNamespace(self.0.as_ptr(), PRIVATE_NAMESPACE_FLAG_DESTROY) };
    }
}

struct Boundary(HANDLE);

impl Drop for Boundary {
    fn drop(&mut self) {
        // SAFETY: Delete the last descriptor value returned by the create/add calls.
        unsafe { DeleteBoundaryDescriptor(self.0) };
    }
}

fn sid(value: &str) -> Result<Local, Error> {
    let wide = wide(value);
    let mut result = null_mut();
    // SAFETY: NUL-terminated SID text from the process principal, and a writable out pointer.
    require(unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut result) })?;
    Local::new(result)
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests;
