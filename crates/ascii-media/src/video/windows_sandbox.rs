use std::{ffi::c_void, mem::size_of, ptr};

use ascii_core::Error;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
        FreeSid,
        Isolation::{CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName},
        PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES,
    },
};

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
            let derive =
                unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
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
}

impl Drop for AppContainer {
    fn drop(&mut self) {
        // SAFETY: this SID was allocated by CreateAppContainerProfile or Derive... and is
        // released with the documented LocalAlloc-compatible FreeSid routine.
        unsafe { FreeSid(self.sid) };
    }
}

pub(super) struct ObjectSecurity(*mut c_void);

impl ObjectSecurity {
    pub(super) fn new() -> Result<Self, Error> {
        // A retained creation handle provides the creator's authority. Give no ordinary
        // same-user opener VM, thread-control, duplicate or ACL-changing rights. An
        // OWNER RIGHTS ACE suppresses implicit owner WRITE_DAC; leaving it out would let
        // another process running as the same owner reopen the object and rewrite its DACL.
        let sddl: Vec<_> = "D:P(A;;GA;;;SY)(A;;RC;;;OW)"
            .encode_utf16()
            .chain([0])
            .collect();
        let mut descriptor = ptr::null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SECURITY_DESCRIPTOR_REVISION,
                &mut descriptor,
                ptr::null_mut(),
            )
        } == 0
            || descriptor.is_null()
        {
            return Err(UNAVAILABLE);
        }
        Ok(Self(descriptor))
    }

    pub(super) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for ObjectSecurity {
    fn drop(&mut self) {
        // SAFETY: the descriptor is allocated by the SDDL conversion API.
        unsafe { LocalFree(self.0) };
    }
}
