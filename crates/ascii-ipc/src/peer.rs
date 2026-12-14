use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{NonNull, null_mut};

use windows_sys::Win32::Foundation::{
    ERROR_NO_TOKEN, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    GetTokenInformation, IsTokenRestricted, PSID, RevertToSelf, TOKEN_ELEVATION, TOKEN_GROUPS,
    TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenElevation,
    TokenIntegrityLevel, TokenIsAppContainer, TokenLogonSid, TokenSessionId, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Pipes::{
    GetNamedPipeClientProcessId, GetNamedPipeClientSessionId, GetNamedPipeServerProcessId,
    GetNamedPipeServerSessionId, ImpersonateNamedPipeClient,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessId, OpenProcess, OpenProcessToken,
    OpenThreadToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, WaitForSingleObject,
};

use crate::{ClientHello, Error, PROTOCOL_VERSION, Session};

#[derive(Eq, PartialEq)]
pub(crate) struct Principal {
    user_sid: String,
    pub(crate) logon_sid: String,
    session: u32,
    integrity_sid: String,
    elevated: bool,
}

impl Principal {
    pub(crate) fn current() -> Result<Self, Error> {
        // SAFETY: The pseudo-handle is valid for this process and is never closed.
        Self::of_process(unsafe { GetCurrentProcess() })
    }

    pub(crate) fn election_name(&self, application: &str) -> String {
        format!(
            "asciiwall-ipc-{application}-{}-{}-{}",
            self.session,
            self.integrity_sid,
            u8::from(self.elevated)
        )
    }

    /// Fixed discovery pipe name of `application` for exactly this principal: the user, logon
    /// session, terminal session, integrity level and elevation all feed the digest, so another
    /// logon or integrity level derives a different name. The name is not a secret or credential.
    pub(crate) fn discovery_name(&self, application: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        for part in [
            self.election_name(application).as_str(),
            self.user_sid.as_str(),
            self.logon_sid.as_str(),
        ] {
            digest.update(part.as_bytes());
            digest.update([0]);
        }
        let digest = digest.finalize();
        let mut name = String::from("asciiwall-discovery-v1-");
        for byte in &digest[..16] {
            name.push_str(&format!("{byte:02x}"));
        }
        name
    }

    pub(crate) fn user_sid(&self) -> &str {
        &self.user_sid
    }

    pub(crate) fn integrity_sid(&self) -> &str {
        &self.integrity_sid
    }

    fn of_process(process: HANDLE) -> Result<Self, Error> {
        let mut token = null_mut();
        // SAFETY: `process` is live for the call and `token` is a writable out parameter.
        require(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
        Self::of_token(&owned(token)?)
    }

    fn of_token(token: &OwnedHandle) -> Result<Self, Error> {
        let mut info = TokenInfo {
            words: [0; 128],
            len: 0,
        };
        // SAFETY: The owned token is live and has TOKEN_QUERY access.
        if unsafe { IsTokenRestricted(token.as_raw_handle()) } != 0
            || token_scalar::<u32>(token, TokenIsAppContainer)? != 0
        {
            return Err(Error::UnauthorizedPeer);
        }
        let session = token_scalar::<u32>(token, TokenSessionId)?;
        if session == 0 {
            return Err(Error::UnauthorizedPeer);
        }
        // SID pointers refer into `info`, and are used before the next query overwrites it.
        let user = info.query(token, TokenUser)?.get::<TOKEN_USER>()?;
        let user_sid = sid_string(user.User.Sid)?;
        let logon = info.query(token, TokenLogonSid)?.get::<TOKEN_GROUPS>()?;
        if logon.GroupCount != 1 {
            return Err(Error::UnauthorizedPeer);
        }
        let logon_sid = sid_string(logon.Groups[0].Sid)?;
        let integrity = info
            .query(token, TokenIntegrityLevel)?
            .get::<TOKEN_MANDATORY_LABEL>()?;
        let integrity_sid = sid_string(integrity.Label.Sid)?;
        let elevation = token_scalar::<TOKEN_ELEVATION>(token, TokenElevation)?;
        Ok(Self {
            user_sid,
            logon_sid,
            session,
            integrity_sid,
            elevated: elevation.TokenIsElevated != 0,
        })
    }
}

/// Only the Windows pipe authentication path can construct this identity. It pins the kernel
/// process object for the duration of the connection instead of treating a PID as a credential.
pub struct PeerIdentity {
    process: OwnedHandle,
}

/// Exposes query/synchronize access to the pinned native peer for controller authorization.
impl AsHandle for PeerIdentity {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.process.as_handle()
    }
}

impl PeerIdentity {
    pub(crate) fn authenticate(pipe: HANDLE, expected: &Principal) -> Result<Self, Error> {
        let (id, session) = endpoint(pipe, false)?;
        if session != expected.session {
            return Err(Error::UnauthorizedPeer);
        }
        // SAFETY: Opens only query/wait rights to the OS-reported local process ID.
        let process =
            owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, id) })?;
        ensure_alive(process.as_raw_handle())?;
        let peer = Self { process };
        if Principal::of_process(peer.process.as_raw_handle())? != *expected {
            return Err(Error::UnauthorizedPeer);
        }
        peer.verify_message(pipe, expected)?;
        Ok(peer)
    }

    pub(crate) fn verify_message(&self, pipe: HANDLE, expected: &Principal) -> Result<(), Error> {
        let (id, session) = endpoint(pipe, false)?;
        ensure_alive(self.process.as_raw_handle())?;
        if id != process_id(self.process.as_raw_handle())? || session != expected.session {
            return Err(Error::UnauthorizedPeer);
        }
        let mut token = null_mut();
        // SAFETY: Query only; never overwrite an unrelated impersonation token on this thread.
        if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } != 0 {
            drop(owned(token)?);
            return Err(Error::UnauthorizedPeer);
        }
        if io::Error::last_os_error().raw_os_error() != Some(ERROR_NO_TOKEN as i32) {
            return Err(Error::UnauthorizedPeer);
        }
        // SAFETY: Called on the pipe I/O thread after reading the first four bytes of a Windows
        // message. Win32 selects the client's security context for that message, not its JSON.
        require(unsafe { ImpersonateNamedPipeClient(pipe) })
            .map_err(|_| Error::UnauthorizedPeer)?;
        let revert = Revert;
        // SAFETY: The thread is impersonating. OpenAsSelf grants only the server's permission to
        // query the token; no I/O, user callbacks or thread switching occur during impersonation.
        let opened =
            require(unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) });
        drop(revert);
        opened.map_err(|_| Error::UnauthorizedPeer)?;
        if Principal::of_token(&owned(token)?)? != *expected {
            return Err(Error::UnauthorizedPeer);
        }
        ensure_alive(self.process.as_raw_handle())
    }

    pub(crate) fn ensure_alive(&self) -> Result<(), Error> {
        ensure_alive(self.process.as_raw_handle())
    }
}

/// A trusted launcher supplies this kernel process handle out of band. A pipe name, user token,
/// process ID from a discovery file, or handshake session string cannot replace it.
pub(crate) struct ControllerProcess(OwnedHandle);

impl ControllerProcess {
    pub(crate) fn from_handle(process: OwnedHandle) -> Result<Self, Error> {
        process_id(process.as_raw_handle())?;
        ensure_alive(process.as_raw_handle())?;
        Ok(Self(process))
    }

    pub(crate) fn verify(&self, pipe: HANDLE, expected: &Principal) -> Result<(), Error> {
        let process = self.0.as_raw_handle();
        let (id, session) = endpoint(pipe, true)?;
        ensure_alive(process)?;
        if id != process_id(process)?
            || session != expected.session
            || Principal::of_process(process)? != *expected
        {
            return Err(Error::UnauthorizedPeer);
        }
        ensure_alive(process)
    }

    pub(crate) fn ensure_alive(&self) -> Result<(), Error> {
        ensure_alive(self.0.as_raw_handle())
    }

    /// Pins the kernel-reported server process of a connected pipe and checks it is a live
    /// process of exactly `expected`'s principal. The PID is only an OS-reported lookup key:
    /// [`Self::verify`] re-reads the pipe after the handle is held, so a server that exited and
    /// whose PID was reused before `OpenProcess` cannot pass.
    pub(crate) fn pin_pipe_server(pipe: HANDLE, expected: &Principal) -> Result<Self, Error> {
        let (id, session) = endpoint(pipe, true)?;
        if session != expected.session {
            return Err(Error::UnauthorizedPeer);
        }
        // SAFETY: Opens only query/wait rights to the OS-reported local server process ID.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, id) };
        if raw.is_null() {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                // The server exited: the endpoint is stale.
                Some(87) => Error::Disconnected,
                // Another user, a higher integrity level or a protected process.
                Some(5) => Error::UnauthorizedPeer,
                _ => error.into(),
            });
        }
        let owner = Self::from_handle(owned(raw)?)?;
        owner.verify(pipe, expected)?;
        Ok(owner)
    }

    /// Full Win32 image path of the pinned process, read from the kernel process object.
    pub(crate) fn image_path(&self) -> Result<std::path::PathBuf, Error> {
        let mut buffer = [0_u16; 1024];
        let mut len = buffer.len() as u32;
        // SAFETY: The handle is live with query-limited access; `buffer` and `len` describe a
        // writable UTF-16 buffer and the call writes at most `len` units including the NUL.
        require(unsafe {
            QueryFullProcessImageNameW(
                self.0.as_raw_handle(),
                PROCESS_NAME_WIN32,
                buffer.as_mut_ptr(),
                &mut len,
            )
        })?;
        let units = buffer.get(..len as usize).ok_or(Error::UnauthorizedPeer)?;
        Ok(std::path::PathBuf::from(
            <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(units),
        ))
    }
}

pub(crate) fn accept_session(peer: &PeerIdentity, hello: ClientHello) -> Result<Session, Error> {
    if hello.protocol_version != PROTOCOL_VERSION {
        return Err(Error::IncompatibleVersion);
    }
    peer.ensure_alive()?;
    Ok(Session {
        protocol_version: PROTOCOL_VERSION,
        session_id: random_id()?,
    })
}

pub(crate) fn random_id() -> Result<String, Error> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| Error::EntropyUnavailable)?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut id = String::with_capacity(32);
    for byte in random {
        id.push(char::from(HEX[usize::from(byte >> 4)]));
        id.push(char::from(HEX[usize::from(byte & 0xf)]));
    }
    Ok(id)
}

fn endpoint(pipe: HANDLE, server: bool) -> Result<(u32, u32), Error> {
    let mut id = 0;
    let mut session = 0;
    // SAFETY: Called with an owned connected pipe and writable out parameters.
    unsafe {
        if server {
            require(GetNamedPipeServerProcessId(pipe, &mut id))?;
            require(GetNamedPipeServerSessionId(pipe, &mut session))?;
        } else {
            require(GetNamedPipeClientProcessId(pipe, &mut id))?;
            require(GetNamedPipeClientSessionId(pipe, &mut session))?;
        }
    }
    Ok((id, session))
}

fn process_id(process: HANDLE) -> Result<u32, Error> {
    // SAFETY: The caller keeps the process handle alive.
    let id = unsafe { GetProcessId(process) };
    if id == 0 {
        Err(io::Error::last_os_error().into())
    } else {
        Ok(id)
    }
}

fn ensure_alive(process: HANDLE) -> Result<(), Error> {
    // SAFETY: The caller keeps the handle alive and gave it SYNCHRONIZE; this call never waits.
    match unsafe { WaitForSingleObject(process, 0) } {
        WAIT_TIMEOUT => Ok(()),
        WAIT_OBJECT_0 => Err(Error::Disconnected),
        _ => Err(io::Error::last_os_error().into()),
    }
}

struct Revert;

impl Drop for Revert {
    fn drop(&mut self) {
        // SAFETY: Runs on the same thread that just impersonated. Continuing as the client on
        // failure would cross the trust boundary; fail closed even during unwinding.
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
    }
}

fn token_scalar<T: Copy + Default>(
    token: &OwnedHandle,
    class: TOKEN_INFORMATION_CLASS,
) -> Result<T, Error> {
    let mut value = T::default();
    let mut returned = 0;
    let len = size_of::<T>() as u32;
    // SAFETY: Private callers pair the documented POD type with its information class.
    // In particular TokenElevation requires exactly sizeof(TOKEN_ELEVATION), not a larger buffer.
    require(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            (&raw mut value).cast(),
            len,
            &mut returned,
        )
    })?;
    if returned != len {
        return Err(Error::UnauthorizedPeer);
    }
    Ok(value)
}

struct TokenInfo {
    words: [usize; 128],
    len: usize,
}

impl TokenInfo {
    fn query(
        &mut self,
        token: &OwnedHandle,
        class: TOKEN_INFORMATION_CLASS,
    ) -> Result<&Self, Error> {
        let mut returned = 0;
        // SAFETY: This aligned writable block stays fixed while the SID pointers are used.
        require(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                class,
                self.words.as_mut_ptr().cast(),
                size_of_val(&self.words) as u32,
                &mut returned,
            )
        })?;
        self.len = returned as usize;
        Ok(self)
    }

    fn get<T: Copy>(&self) -> Result<T, Error> {
        if self.len < size_of::<T>() {
            return Err(Error::UnauthorizedPeer);
        }
        // SAFETY: `query` initialized this block via a successful GetTokenInformation.
        // Private callers use only the documented integer/raw-pointer structure for its class.
        Ok(unsafe { self.words.as_ptr().cast::<T>().read_unaligned() })
    }
}

fn sid_string(sid: PSID) -> Result<String, Error> {
    let mut raw = null_mut();
    // SAFETY: All callers pass a populated SID from the OS while its token information lives.
    require(unsafe { ConvertSidToStringSidW(sid, &mut raw) })?;
    let raw = Local::new(raw.cast())?;
    // Windows SIDs have at most 15 subauthorities. Bound the scan even for this OS-owned string.
    for len in 0..192 {
        // SAFETY: Each preceding unit is known non-null; the API returns a null-terminated string.
        if unsafe { *raw.0.as_ptr().cast::<u16>().add(len) } == 0 {
            // SAFETY: The scan established these units live in the LocalAlloc allocation.
            let wide = unsafe { std::slice::from_raw_parts(raw.0.as_ptr().cast::<u16>(), len) };
            return String::from_utf16(wide).map_err(|_| Error::UnauthorizedPeer);
        }
    }
    Err(Error::UnauthorizedPeer)
}

pub(crate) struct Local(pub(crate) NonNull<std::ffi::c_void>);

impl Local {
    pub(crate) fn new(raw: *mut std::ffi::c_void) -> Result<Self, Error> {
        NonNull::new(raw).map(Self).ok_or(Error::UnauthorizedPeer)
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: `Local` uniquely owns this successful LocalAlloc result.
        unsafe { LocalFree(self.0.as_ptr()) };
    }
}

pub(crate) fn require(result: i32) -> Result<(), Error> {
    if result == 0 {
        Err(io::Error::last_os_error().into())
    } else {
        Ok(())
    }
}

pub(crate) fn owned(raw: HANDLE) -> Result<OwnedHandle, Error> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: All private callers transfer a unique successful Win32 handle, not a pseudo-handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}
