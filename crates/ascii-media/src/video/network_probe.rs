//! Test-only policy observations; these records never contribute to the socket denial mask.

use std::{mem::size_of, ptr};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_DATA, GetLastError},
    NetworkManagement::WindowsFirewall::{
        NETISO_ERROR_TYPE_NONE, NetworkIsolationDiagnoseConnectFailureAndGetInfo,
    },
    Security::{
        GetTokenInformation, SID_AND_ATTRIBUTES, TOKEN_GROUPS, TOKEN_QUERY, TokenCapabilities,
        TokenIsAppContainer,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

use super::process::{own, raw};
#[cfg(test)]
use windows_sys::Win32::NetworkManagement::WindowsFirewall::{
    NETISO_ERROR_TYPE_INTERNET_CLIENT, NETISO_ERROR_TYPE_INTERNET_CLIENT_SERVER,
    NETISO_ERROR_TYPE_PRIVATE_NETWORK,
};

/// Probe slots in the access-probe reply: a `u32` denial mask followed by one
/// `status:u8, code:u32` record per attempt, in the order of [`PROBES`].
pub(super) const PROBES: [(&str, &str); 6] = [
    ("boundary_probe.file_read_open", "win32"),
    ("boundary_probe.file_write_open", "win32"),
    ("boundary_probe.loopback_connect", "wsa"),
    ("boundary_probe.child_spawn", "win32"),
    ("boundary_probe.dns_resolve", "wsa"),
    ("boundary_probe.nested_media_open", "win32"),
];
pub(super) const REPLY_BYTES: usize = 4 + PROBES.len() * 5;
/// Every attempt must be explicitly refused by the OS for the strict scenario to pass.
#[cfg(test)]
pub(super) const DENIAL_MASK: u32 = (1 << PROBES.len()) - 1;
/// Resolver name used by the DNS probe. `.invalid` is reserved (RFC 6761) and can never
/// legitimately resolve; only the OS-level refusal `WSAEACCES` counts as denial.
pub(super) const DNS_PROBE_NAME: &str = "asciiwall-sec002-dns-probe.invalid";
/// The nested-media probe opens `<approved sentinel path><suffix>`, standing in for a
/// playlist/concat entry that a demuxer would resolve next to the approved input.
pub(super) const NESTED_MEDIA_SUFFIX: &str = ".nested-media";

// Each record is a Win32 status plus a numeric result. MAX status means not attempted,
// not a Win32 success or denial. Nothing here serializes SIDs, pointers, or names.
const NOT_ATTEMPTED: u32 = u32::MAX;
const RECORD_BYTES: usize = 8;
pub(super) const BYTES: usize = 3 * RECORD_BYTES;
const LOOPBACK: [u16; 10] = [49, 50, 55, 46, 48, 46, 48, 46, 49, 0]; // 127.0.0.1

pub(super) fn observe(attempted_connect: bool) -> [u8; BYTES] {
    let [app_container, capabilities] = token_policy();
    let mut isolation = NETISO_ERROR_TYPE_NONE;
    let win32 = if attempted_connect {
        // Only the fixed IPv4 literal is queried. This API diagnoses policy; it is
        // not another connectivity test and does not change firewall configuration.
        unsafe {
            NetworkIsolationDiagnoseConnectFailureAndGetInfo(LOOPBACK.as_ptr(), &mut isolation)
        }
    } else {
        NOT_ATTEMPTED
    };
    let mut bytes = [0; BYTES];
    for (slot, (status, value)) in bytes.as_chunks_mut::<RECORD_BYTES>().0.iter_mut().zip([
        app_container,
        capabilities,
        (win32, if win32 == 0 { isolation as u32 } else { 0 }),
    ]) {
        slot[..4].copy_from_slice(&status.to_le_bytes());
        slot[4..].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn token_policy() -> [(u32, u32); 2] {
    let mut token = ptr::null_mut();
    // SAFETY: query only the worker's own primary token; no token is created or modified.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        let status = unsafe { GetLastError() };
        return [(status, 0); 2];
    }
    let Ok(token) = own(token) else {
        return [(ERROR_INVALID_DATA, 0); 2];
    };
    let token = raw(&token);
    let mut length = 0;
    let mut is_app_container = 0u32;
    let app_container = if unsafe {
        GetTokenInformation(
            token,
            TokenIsAppContainer,
            (&raw mut is_app_container).cast(),
            size_of::<u32>() as u32,
            &mut length,
        )
    } == 0
    {
        (unsafe { GetLastError() }, 0)
    } else if length as usize != size_of::<u32>() {
        (ERROR_INVALID_DATA, 0)
    } else {
        (0, u32::from(is_app_container != 0))
    };

    // TOKEN_GROUPS is variable length and includes pointer-aligned entries. Keep the
    // observation bounded; an oversized result is reported as a Win32 query error.
    // We need only the capability count, not the SID values or their attributes.
    let mut groups = [0usize; 512];
    let capacity = size_of::<[usize; 512]>();
    let capabilities = if unsafe {
        GetTokenInformation(
            token,
            TokenCapabilities,
            groups.as_mut_ptr().cast(),
            capacity as u32,
            &mut length,
        )
    } == 0
    {
        (unsafe { GetLastError() }, 0)
    } else if (length as usize) < size_of::<u32>() || length as usize > capacity {
        (ERROR_INVALID_DATA, 0)
    } else {
        let offset = std::mem::offset_of!(TOKEN_GROUPS, Groups);
        let count = unsafe { (*groups.as_ptr().cast::<TOKEN_GROUPS>()).GroupCount };
        let capacity = (length as usize).saturating_sub(offset) / size_of::<SID_AND_ATTRIBUTES>();
        if count as usize > capacity {
            (ERROR_INVALID_DATA, 0)
        } else {
            (0, count)
        }
    };
    [app_container, capabilities]
}

#[cfg(test)]
pub(super) fn report(bytes: &[u8; BYTES]) {
    use super::process::diagnostic;

    for (index, slot) in bytes.as_chunks::<RECORD_BYTES>().0.iter().enumerate() {
        let status = u32::from_le_bytes(slot[..4].try_into().unwrap());
        let value = u32::from_le_bytes(slot[4..].try_into().unwrap());
        let stage = match index {
            0 => "boundary_probe.token_app_container",
            1 => "boundary_probe.token_capability_count",
            _ => "boundary_probe.network_policy",
        };
        if status == NOT_ATTEMPTED {
            diagnostic(stage, "inconclusive_not_attempted", 0);
        } else if status != 0 {
            diagnostic(stage, "inconclusive_win32", status);
        } else if index != 2 {
            diagnostic(stage, "result", value);
        } else {
            diagnostic(stage, policy_label(value as i32), value);
        }
    }
}

#[cfg(test)]
fn policy_label(isolation: i32) -> &'static str {
    match isolation {
        NETISO_ERROR_TYPE_NONE => "inconclusive_none",
        NETISO_ERROR_TYPE_PRIVATE_NETWORK => "missing_private_network_capability",
        NETISO_ERROR_TYPE_INTERNET_CLIENT => "missing_internet_client_capability",
        NETISO_ERROR_TYPE_INTERNET_CLIENT_SERVER => "missing_internet_client_server_capability",
        _ => "inconclusive_unknown_result",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundary_contract_network_policy_labels_are_separate_from_socket_denial() {
        assert_eq!(policy_label(NETISO_ERROR_TYPE_NONE), "inconclusive_none");
        assert_eq!(
            policy_label(NETISO_ERROR_TYPE_PRIVATE_NETWORK),
            "missing_private_network_capability"
        );
        assert_eq!(policy_label(i32::MAX), "inconclusive_unknown_result");
    }
}
