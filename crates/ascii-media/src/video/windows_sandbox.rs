use std::{
    mem::{size_of, zeroed},
    ptr,
};

use ascii_core::Error;
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE},
    Security::{
        ACL, ACL_REVISION, AddAccessAllowedAce, FreeSid, GetLengthSid, InitializeAcl,
        InitializeSecurityDescriptor, PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES,
        SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl,
    },
    Security::Isolation::{CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName},
};
#[cfg(any(test, feature = "worker-diagnostics"))]
use windows_sys::Win32::Foundation::GetLastError;

use super::process::UNAVAILABLE;
#[cfg(any(test, feature = "worker-diagnostics"))]
use super::process::diagnostic;

// The worker has no declared AppContainer capabilities: in particular it receives no
// internetClient, privateNetworkClientServer, broadFileSystemAccess, or device capability.
const PROFILE_NAME: &str = "astraive.asciiwall.mediaworker";
const PROFILE_DISPLAY: &str = "AsciiWall media worker";
const PROFILE_DESCRIPTION: &str = "Restricted decoder process for approved media bytes";
const HRESULT_ALREADY_EXISTS: i32 = 0x8007_00b7u32 as i32;
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

pub(super) struct AppContainer {
    sid: PSID,
}

impl AppContainer {
    pub(super) fn create() -> Result<Self, Error> {
        let name: Vec<_> = PROFILE_NAME.encode_utf16().chain([0]).collect();
        let display: Vec<_> = PROFILE_DISPLAY.encode_utf16().chain([0]).collect();
        let description: Vec<_> = PROFILE_DESCRIPTION.encode_utf16().chain([0]).collect();
        let mut sid = ptr::null_mut();

        // Creating the profile with an empty capability list is intentional. If profile
        // provisioning is unavailable, do not fall back to the unrestricted caller token.
        // SAFETY: all strings are NUL-terminated and outlive the call; no capabilities are
        // requested and the SID output is writable.
        let result = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                display.as_ptr(),
                description.as_ptr(),
                ptr::null(),
                0,
                &mut sid,
            )
        };
        if result == HRESULT_ALREADY_EXISTS {
            // SAFETY: the static, NUL-terminated profile name is valid and the output is writable.
            let derive = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
            if derive < 0 {
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("profile.derive_sid", "hresult", derive as u32);
                return Err(UNAVAILABLE);
            }
        } else if result < 0 {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("profile.create", "hresult", result as u32);
            return Err(UNAVAILABLE);
        }
        if sid.is_null() {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("profile.null_sid", "result", 0);
            return Err(UNAVAILABLE);
        }
        Ok(Self { sid })
    }

    pub(super) fn capabilities(&self) -> SECURITY_CAPABILITIES {
        SECURITY_CAPABILITIES {
            AppContainerSid: self.sid,
            Capabilities: ptr::null_mut(),
            CapabilityCount: 0,
            Reserved: 0,
        }
    }

    pub(super) fn pipe_security(&self) -> Result<PipeSecurity, Error> {
        PipeSecurity::new(self.sid)
    }
}

impl Drop for AppContainer {
    fn drop(&mut self) {
        // SAFETY: this SID was allocated by CreateAppContainerProfile or Derive... and is
        // released with the documented LocalAlloc-compatible FreeSid routine.
        unsafe { FreeSid(self.sid) };
    }
}

pub(super) struct PipeSecurity {
    descriptor: SECURITY_DESCRIPTOR,
    acl: Vec<usize>,
}

impl PipeSecurity {
    fn new(app_container_sid: PSID) -> Result<Self, Error> {
        // The client pipe handle is the worker's only bootstrap channel. Grant the package
        // SID only; never reuse the controller's broader default DACL for this endpoint.
        let sid_length = unsafe { GetLengthSid(app_container_sid) };
        if sid_length == 0 {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.sid_length", "result", 0);
            return Err(UNAVAILABLE);
        }
        let sid_bytes = usize::try_from(sid_length).map_err(|_| UNAVAILABLE)?;
        let ace_bytes = size_of::<windows_sys::Win32::Security::ACCESS_ALLOWED_ACE>()
            .checked_sub(size_of::<u32>())
            .and_then(|header| header.checked_add(sid_bytes))
            .ok_or(Error::SizeOverflow)?;
        let acl_bytes = size_of::<ACL>().checked_add(ace_bytes).ok_or(Error::SizeOverflow)?;
        if acl_bytes > u16::MAX as usize {
            return Err(Error::SizeOverflow);
        }
        let words = acl_bytes.div_ceil(size_of::<usize>());
        let mut acl = Vec::new();
        acl.try_reserve_exact(words).map_err(|_| Error::AllocationFailed)?;
        acl.resize(words, 0);
        let acl_ptr = acl.as_mut_ptr().cast::<ACL>();

        // SAFETY: `acl` is aligned, zeroed, and large enough for the single package-SID ACE.
        if unsafe { InitializeAcl(acl_ptr, acl_bytes as u32, ACL_REVISION) } == 0 {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.initialize_acl", "win32", unsafe { GetLastError() });
            return Err(UNAVAILABLE);
        }
        if unsafe {
            AddAccessAllowedAce(
                acl_ptr,
                ACL_REVISION,
                GENERIC_READ | GENERIC_WRITE,
                app_container_sid,
            )
        } == 0
        {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.add_package_ace", "win32", unsafe { GetLastError() });
            return Err(UNAVAILABLE);
        }

        // SAFETY: descriptor and ACL are writable and remain owned by this object until
        // CreateNamedPipeW has copied the security descriptor.
        let mut descriptor: SECURITY_DESCRIPTOR = unsafe { zeroed() };
        if unsafe {
            InitializeSecurityDescriptor(
                (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                SECURITY_DESCRIPTOR_REVISION,
            )
        } == 0
        {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.initialize_security_descriptor", "win32", unsafe { GetLastError() });
            return Err(UNAVAILABLE);
        }
        if unsafe {
            SetSecurityDescriptorDacl(
                (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                1,
                acl_ptr,
                0,
            )
        } == 0
        {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.set_security_descriptor_dacl", "win32", unsafe { GetLastError() });
            return Err(UNAVAILABLE);
        }
        Ok(Self { descriptor, acl })
    }

    pub(super) fn attributes(&mut self) -> SECURITY_ATTRIBUTES {
        // Keep both backing allocations in `self` through the CreateNamedPipeW call.
        let _ = &self.acl;
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (&mut self.descriptor as *mut SECURITY_DESCRIPTOR).cast(),
            bInheritHandle: 0,
        }
    }
}
