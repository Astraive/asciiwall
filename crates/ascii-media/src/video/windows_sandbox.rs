use std::{
    mem::{size_of, zeroed},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};

use ascii_core::Error;
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE},
    Security::{
        ACL, ACL_REVISION, AddAccessAllowedAce, FreeSid, GetLengthSid, GetTokenInformation,
        InitializeAcl, InitializeSecurityDescriptor, PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES,
        SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl, TokenLogonSid, TOKEN_GROUPS, TOKEN_QUERY,
    },
    Security::Isolation::{CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName},
    System::Threading::{GetCurrentProcess, OpenProcessToken},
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
        let mut token_handle: windows_sys::Win32::Foundation::HANDLE = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token_handle) } == 0 {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.open_parent_token", "win32", unsafe { GetLastError() });
            return Err(UNAVAILABLE);
        }
        if token_handle.is_null() {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.open_parent_token", "result", 0);
            return Err(UNAVAILABLE);
        }
        // SAFETY: OpenProcessToken returned a new owned token handle.
        let token = unsafe { OwnedHandle::from_raw_handle(token_handle) };
        let mut token_information = [0usize; 128];
        let information_bytes = (token_information.len() * size_of::<usize>()) as u32;
        let mut returned_bytes = 0;
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenLogonSid,
                token_information.as_mut_ptr().cast(),
                information_bytes,
                &mut returned_bytes,
            )
        } == 0
        {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.get_logon_sid", "win32", unsafe { GetLastError() });
            return Err(UNAVAILABLE);
        }
        if returned_bytes > information_bytes {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.get_logon_sid", "required_length", returned_bytes);
            return Err(UNAVAILABLE);
        }
        let groups = token_information.as_ptr().cast::<TOKEN_GROUPS>();
        if unsafe { (*groups).GroupCount } != 1 {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.get_logon_sid", "group_count", unsafe { (*groups).GroupCount });
            return Err(UNAVAILABLE);
        }
        let logon_sid = unsafe { (*groups).Groups[0].Sid };
        let logon_sid_length = unsafe { GetLengthSid(logon_sid) };
        let app_container_sid_length = unsafe { GetLengthSid(app_container_sid) };
        if logon_sid.is_null() || logon_sid_length == 0 || app_container_sid_length == 0 {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.sid_length", "result", 0);
            return Err(UNAVAILABLE);
        }

        let ace_header = size_of::<windows_sys::Win32::Security::ACCESS_ALLOWED_ACE>()
            .checked_sub(size_of::<u32>())
            .ok_or(Error::SizeOverflow)?;
        let logon_ace_bytes = ace_header
            .checked_add(usize::try_from(logon_sid_length).map_err(|_| Error::SizeOverflow)?)
            .ok_or(Error::SizeOverflow)?;
        let package_ace_bytes = ace_header
            .checked_add(usize::try_from(app_container_sid_length).map_err(|_| Error::SizeOverflow)?)
            .ok_or(Error::SizeOverflow)?;
        let acl_bytes = size_of::<ACL>()
            .checked_add(logon_ace_bytes)
            .and_then(|size| size.checked_add(package_ace_bytes))
            .ok_or(Error::SizeOverflow)?;
        if acl_bytes > u16::MAX as usize {
            return Err(Error::SizeOverflow);
        }
        let words = acl_bytes.div_ceil(size_of::<usize>());
        let mut acl = Vec::new();
        acl.try_reserve_exact(words).map_err(|_| Error::AllocationFailed)?;
        acl.resize(words, 0);
        let acl_ptr = acl.as_mut_ptr().cast::<ACL>();

        // The broker pipe needs both the AppContainer package SID and its base logon SID
        // for the Windows access check. Other logon-session clients are rejected by the
        // parent-side pipe-client PID check before any handles or media data are sent.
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
                logon_sid,
            )
        } == 0
        {
            #[cfg(any(test, feature = "worker-diagnostics"))]
            diagnostic("pipe.add_logon_ace", "win32", unsafe { GetLastError() });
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
