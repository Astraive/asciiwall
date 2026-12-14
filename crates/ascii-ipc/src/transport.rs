use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use windows_sys::Win32::Foundation::{
    ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_CONNECTED, HANDLE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, SYNCHRONIZE, WriteFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PeekNamedPipe,
};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent};

use crate::peer::{Local, Principal, owned, require};
use crate::{Error, checked_body_len, decode_body, encode_frame};

// Do not grant GENERIC_WRITE: it includes FILE_CREATE_PIPE_INSTANCE on named pipes.
const CLIENT_ACCESS: u32 = SYNCHRONIZE | FILE_READ_ATTRIBUTES | FILE_READ_DATA | FILE_WRITE_DATA;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const PIPE_BUFFER_BYTES: u32 = 16 << 10;

fn pipe_name(route: &str) -> Vec<u16> {
    full_pipe_name(&format!("asciiwall-ipc-{route}"))
}

fn full_pipe_name(name: &str) -> Vec<u16> {
    format!(r"\\.\pipe\{name}")
        .encode_utf16()
        .chain([0])
        .collect()
}

pub(crate) struct Pipe {
    file: OwnedHandle,
    event: OwnedHandle,
    data: Vec<u8>,
    server: bool,
}

impl Pipe {
    pub(crate) fn bind(principal: &Principal, route: &str) -> Result<Self, Error> {
        Self::bind_wide(principal, &pipe_name(route))
    }

    /// Binds a fixed, application-owned name such as the per-principal discovery pipe. The same
    /// first-instance and logon-SID rules apply as for a random route.
    pub(crate) fn bind_named(principal: &Principal, name: &str) -> Result<Self, Error> {
        Self::bind_wide(principal, &full_pipe_name(name))
    }

    fn bind_wide(principal: &Principal, name: &[u16]) -> Result<Self, Error> {
        // Private/no inherited ACEs. The logon SID is stricter than a user SID shared across many
        // logons. OWNER RIGHTS prevents the normal owner-only implicit WRITE_DAC grant.
        let sddl: Vec<u16> = format!(
            "D:P(A;;0x{CLIENT_ACCESS:x};;;{})(A;;RC;;;OW)",
            principal.logon_sid
        )
        .encode_utf16()
        .chain([0])
        .collect();
        let mut descriptor = null_mut();
        // SAFETY: SDDL is NUL-terminated and the descriptor output is writable.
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
        // SAFETY: Name and security descriptor are live through creation. The first-instance flag
        // makes occupants (including foreign/stale endpoint owners) an error rather than attaching
        // to or replacing them. We retain this sole instance through all client disconnects.
        let file = owned(unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER_BYTES,
                PIPE_BUFFER_BYTES,
                0,
                &attributes,
            )
        })?;
        Self::new(file, true)
    }

    pub(crate) fn open(route: &str) -> Result<Self, Error> {
        Self::open_as(route, SECURITY_IDENTIFICATION)
    }

    pub(crate) fn open_named(name: &str) -> Result<Self, Error> {
        Self::open_wide(&full_pipe_name(name), SECURITY_IDENTIFICATION)
    }

    fn open_as(route: &str, security: u32) -> Result<Self, Error> {
        Self::open_wide(&pipe_name(route), security)
    }

    fn open_wide(name: &[u16], security: u32) -> Result<Self, Error> {
        // SAFETY: The local pipe name is NUL-terminated. No write occurs until the caller verifies
        // the exact trusted controller process. Identification level gives even a wrong server no
        // impersonation rights. No inherited handles or globally shared objects are used.
        let file = owned(unsafe {
            CreateFileW(
                name.as_ptr(),
                CLIENT_ACCESS,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | security,
                null_mut(),
            )
        })?;
        Self::new(file, false)
    }

    fn new(file: OwnedHandle, server: bool) -> Result<Self, Error> {
        // SAFETY: Creates a noninheritable unnamed manual-reset event for serialized overlapped I/O.
        let event = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
        Ok(Self {
            file,
            event,
            data: Vec::new(),
            server,
        })
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.file.as_raw_handle()
    }

    pub(crate) fn accept(&mut self) -> Result<(), Error> {
        self.accept_within(IO_TIMEOUT)
    }

    /// Waits at most `timeout` for a client, so an owner can observe a stop request promptly.
    pub(crate) fn accept_within(&mut self, timeout: Duration) -> Result<(), Error> {
        let result = self.transfer(Instant::now() + timeout, |file, ov| {
            // SAFETY: `transfer` holds the file and overlapped block alive to completion.
            unsafe { ConnectNamedPipe(file, ov) }
        });
        match result {
            Ok(_) => Ok(()),
            Err(Error::Io(err)) if err.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) => {
                Ok(())
            }
            Err(err) => {
                self.disconnect();
                Err(err)
            }
        }
    }

    pub(crate) fn disconnect(&mut self) {
        // SAFETY: A listener connection uses this once; no asynchronous I/O is outstanding.
        // A closed or never connected client also needs no flushing before the instance is reused.
        unsafe { DisconnectNamedPipe(self.raw()) };
    }

    /// Checks for input or a broken connection without consuming the next message. In
    /// particular this does not change the message whose writer the server will impersonate.
    pub(crate) fn readable(&self) -> Result<bool, Error> {
        let mut available = 0;
        // SAFETY: This is an overlapped pipe with a single read owner. We ask only for
        // metadata; `available` is writable and no pointers escape the call.
        require(unsafe {
            PeekNamedPipe(
                self.raw(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        })?;
        Ok(available != 0)
    }

    /// At the envelope limit, give the client its usual idle I/O window to consume the
    /// final reply. Stop sooner if it closes or tries to send another frame.
    pub(crate) fn wait_for_client_at_limit(&self) {
        let mut prefix = [0; 4];
        let _ = self.read(
            Instant::now() + IO_TIMEOUT,
            prefix.as_mut_ptr(),
            prefix.len(),
        );
    }

    pub(crate) fn receive<T: DeserializeOwned>(
        &mut self,
        authenticate: impl FnOnce(HANDLE) -> Result<(), Error>,
    ) -> Result<T, Error> {
        self.receive_limited(crate::MAX_CONTROL_BYTES, authenticate)
    }

    pub(crate) fn receive_limited<T: DeserializeOwned>(
        &mut self,
        limit: usize,
        authenticate: impl FnOnce(HANDLE) -> Result<(), Error>,
    ) -> Result<T, Error> {
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut prefix = [0; 4];
        if self.server {
            if !matches!(
                self.read(deadline, prefix.as_mut_ptr(), prefix.len())?,
                Transfer::MoreData
            ) {
                return Err(Error::InvalidFrame);
            }
        } else {
            self.read_exact(deadline, prefix.as_mut_ptr(), prefix.len())?;
        }
        let len = checked_body_len(prefix)?;
        if len > limit {
            return Err(Error::MessageTooLarge);
        }
        authenticate(self.raw())?;
        self.data.resize(len, 0);
        let buffer = self.data.as_mut_ptr();
        if self.server {
            if !matches!(self.read(deadline, buffer, len)?, Transfer::Complete(read) if read as usize == len)
            {
                return Err(Error::InvalidFrame);
            }
        } else {
            // The peer is already the exact pinned controller, so partial response reads can use
            // the default byte mode. Do not request GENERIC_WRITE merely to set a read mode.
            self.read_exact(deadline, buffer, len)?;
        }
        decode_body(&self.data)
    }

    fn read(&self, deadline: Instant, buffer: *mut u8, len: usize) -> Result<Transfer, Error> {
        self.transfer(deadline, |file, ov| {
            // SAFETY: Private callers supply a writable, live initialized buffer of at least
            // `len` bytes; `transfer` completes/cancels this read before the buffer is reused.
            unsafe { ReadFile(file, buffer, len as u32, null_mut(), ov) }
        })
    }

    fn read_exact(&self, deadline: Instant, buffer: *mut u8, len: usize) -> Result<(), Error> {
        let mut offset = 0;
        while offset < len {
            match self.read(deadline, buffer.wrapping_add(offset), len - offset)? {
                Transfer::Complete(read) if read > 0 && read as usize <= len - offset => {
                    offset += read as usize;
                }
                _ => return Err(Error::InvalidFrame),
            }
        }
        Ok(())
    }

    pub(crate) fn send<T: Serialize>(&mut self, value: &T) -> Result<(), Error> {
        encode_frame(value, &mut self.data)?;
        self.send_encoded(&self.data)
    }

    pub(crate) fn send_encoded(&self, encoded: &[u8]) -> Result<(), Error> {
        let buffer = encoded.as_ptr();
        let len = encoded.len() as u32;
        match self.transfer(Instant::now() + IO_TIMEOUT, |file, ov| {
            // SAFETY: The encoded buffer remains live and immutable until I/O completes.
            unsafe { WriteFile(file, buffer, len, null_mut(), ov) }
        })? {
            Transfer::Complete(written) if written == len => Ok(()),
            _ => Err(Error::InvalidFrame),
        }
    }

    fn transfer(
        &self,
        deadline: Instant,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> Result<Transfer, Error> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(Error::TimedOut)?;
        let event = self.event.as_raw_handle();
        let file = self.raw();
        // SAFETY: The event belongs exclusively to this serialized I/O owner.
        require(unsafe { ResetEvent(event) })?;
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..OVERLAPPED::default()
        };
        let started = start(file, &mut ov);
        if started == 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_MORE_DATA) => return Ok(Transfer::MoreData),
                Some(ERROR_IO_PENDING) => {}
                _ => return Err(error.into()),
            }
        }
        let mut count = 0;
        // SAFETY: A single operation owns these pointers until this function returns. For an
        // immediate completion this collects the byte count without waiting.
        if unsafe {
            GetOverlappedResultEx(
                file,
                &ov,
                &mut count,
                remaining.as_millis().max(1) as u32,
                0,
            )
        } != 0
        {
            return Ok(Transfer::Complete(count));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_MORE_DATA as i32) {
            return Ok(Transfer::MoreData);
        }
        // SAFETY: Even when cancellation races successful I/O, drain the result before the
        // OVERLAPPED, event, and buffer go out of scope. This is a local pipe driver operation.
        unsafe {
            CancelIoEx(file, &ov);
            GetOverlappedResult(file, &ov, &mut count, 1);
        }
        if error.raw_os_error() == Some(WAIT_TIMEOUT as i32) {
            Err(Error::TimedOut)
        } else {
            Err(error.into())
        }
    }
}

enum Transfer {
    MoreData,
    Complete(u32),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peer::{PeerIdentity, accept_session};
    use crate::{ClientHello, MAX_CONTROL_BYTES, PROTOCOL_VERSION};

    #[test]
    fn occupied_pipe_name_fails_closed_without_adopting_the_existing_instance() {
        let name = format!("ascii-ipc-occupied-{}", std::process::id());
        let owner = Principal::current().unwrap();
        let path = pipe_name(&name);
        // SAFETY: A disposable test name and null security attributes create an independent
        // endpoint with the OS default DACL, not an instance made by the application.
        let existing = owned(unsafe {
            CreateNamedPipeW(
                path.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                null(),
            )
        })
        .unwrap();
        // Windows can report the single instance as busy before checking the first-instance flag.
        // Test that bind returns no usable server, not which failing kernel check ran first.
        match Pipe::bind(&owner, &name) {
            Err(Error::Io(_)) => {}
            Err(error) => panic!("occupied pipe did not fail at Win32 I/O: {error}"),
            Ok(_) => panic!("bind must not adopt or create a server while the pipe is occupied"),
        }
        drop(existing);
        assert!(Pipe::bind(&owner, &name).is_ok());
    }

    #[test]
    fn oversized_prefix_is_denied_before_authentication_or_growth() {
        let name = format!("ascii-ipc-length-{}", std::process::id());
        let owner = Principal::current().unwrap();
        let mut server = Pipe::bind(&owner, &name).unwrap();
        let client = Pipe::open(&name).unwrap();
        server.accept().unwrap();
        let mut message = [0; 5];
        message[..4].copy_from_slice(&(MAX_CONTROL_BYTES as u32 + 1).to_le_bytes());
        client.send_encoded(&message).unwrap();
        assert!(matches!(
            server.receive::<ClientHello>(|_| panic!("oversized frame must not reach auth")),
            Err(Error::MessageTooLarge)
        ));
        assert_eq!(server.data.capacity(), 0);
    }

    #[test]
    fn anonymous_security_context_cannot_obtain_a_session() {
        let name = format!("ascii-ipc-anon-{}", std::process::id());
        let owner = Principal::current().unwrap();
        let mut server = Pipe::bind(&owner, &name).unwrap();
        // SECURITY_ANONYMOUS is the zero quality-of-service level.
        let mut client = Pipe::open_as(&name, 0).unwrap();
        server.accept().unwrap();
        client
            .send(&ClientHello {
                protocol_version: PROTOCOL_VERSION,
            })
            .unwrap();
        assert!(matches!(
            server.receive::<ClientHello>(
                |handle| PeerIdentity::authenticate(handle, &owner).map(|_| ())
            ),
            Err(Error::UnauthorizedPeer)
        ));
        assert_eq!(server.data.capacity(), 0);
    }

    #[test]
    fn handshake_version_is_checked_after_real_pipe_authentication() {
        let name = format!("ascii-ipc-version-{}", std::process::id());
        let owner = Principal::current().unwrap();
        let mut server = Pipe::bind(&owner, &name).unwrap();
        let mut client = Pipe::open(&name).unwrap();
        server.accept().unwrap();
        client
            .send(&ClientHello {
                protocol_version: PROTOCOL_VERSION + 1,
            })
            .unwrap();
        let mut peer = None;
        let hello = server
            .receive(|handle| {
                peer = Some(PeerIdentity::authenticate(handle, &owner)?);
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            accept_session(&peer.unwrap(), hello),
            Err(Error::IncompatibleVersion)
        ));
    }
}
