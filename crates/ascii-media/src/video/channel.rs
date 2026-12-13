use std::{
    ffi::c_void,
    io::{self, Read, Write},
    os::windows::io::OwnedHandle,
    ptr,
    time::Duration,
};

use ascii_core::Error;
use windows_sys::Win32::{
    Foundation::{
        DUPLICATE_SAME_ACCESS, ERROR_INVALID_ADDRESS, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0,
    },
    System::{
        Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory},
        Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MEM_PRIVATE,
            MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, PAGE_READONLY,
            PAGE_READWRITE, VIRTUAL_ALLOCATION_TYPE, VirtualAlloc, VirtualAllocEx, VirtualFree,
            VirtualProtectEx, VirtualQuery,
        },
        Threading::{
            CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, SetEvent, WaitForSingleObject,
        },
    },
};

#[cfg(any(test, feature = "worker-diagnostics"))]
use super::process::diagnostic;
use super::{
    process::{UNAVAILABLE, View, duplicate_local, own, raw},
    windows_sandbox::ObjectSecurity,
};

pub(super) const MAILBOX_BYTES: usize = 4096;
const LENGTH_BYTES: usize = 4;
// The x64 process ABI uses 64-bit handle values. This page contains no media or parent handles.
pub(super) const BOOTSTRAP_BYTES: usize = 8 * 8;
pub(super) const CANDIDATES: usize = 8;
// VirtualAlloc's documented winnt.h flag is missing from the pinned windows-sys bindings.
const MEM_TOP_DOWN: VIRTUAL_ALLOCATION_TYPE = 0x0010_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const WORKER_WAIT_MS: u32 = Duration::from_secs(60).as_millis() as u32;

pub(super) type Locations = [usize; CANDIDATES];

pub(super) struct Reservations(Locations);

impl Reservations {
    pub(super) fn new() -> Result<Self, Error> {
        let mut reservations = Self([0; CANDIDATES]);
        for (index, address) in reservations.0.iter_mut().enumerate() {
            // These are OS-selected local address candidates, not claims about the child layout.
            // Holding them until spawn makes them distinct. A child collision is checked below.
            // Use both allocation directions to avoid tightly clustering every candidate.
            let direction = if index % 2 == 0 { 0 } else { MEM_TOP_DOWN };
            *address =
                unsafe { VirtualAlloc(ptr::null(), 1, MEM_RESERVE | direction, PAGE_NOACCESS) }
                    as usize;
            if *address == 0 {
                return Err(Error::AllocationFailed);
            }
        }
        Ok(reservations)
    }

    pub(super) fn locations(&self) -> &Locations {
        &self.0
    }

    pub(super) fn install(
        &self,
        process: HANDLE,
        challenge: u128,
        handles: [usize; 6],
    ) -> Result<(), Error> {
        let mut data = [0; BOOTSTRAP_BYTES];
        data[..16].copy_from_slice(&challenge.to_le_bytes());
        for (handle, word) in handles.into_iter().zip(data[16..].chunks_exact_mut(8)) {
            word.copy_from_slice(&handle.to_le_bytes());
        }
        for &candidate in &self.0 {
            // SAFETY: the retained process is still suspended. VirtualAllocEx checks the
            // remote address and does not replace pre-existing allocations or mappings.
            let address = unsafe {
                VirtualAllocEx(
                    process,
                    candidate as *const c_void,
                    BOOTSTRAP_BYTES,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                )
            };
            if address.is_null() {
                let status = unsafe { GetLastError() };
                if status == ERROR_INVALID_ADDRESS {
                    continue;
                }
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("bootstrap.reserve_child_page", "win32", status);
                return Err(UNAVAILABLE);
            }
            let mut copied = 0;
            let mut previous = 0;
            if address as usize != candidate
                || unsafe {
                    WriteProcessMemory(
                        process,
                        address,
                        data.as_ptr().cast(),
                        data.len(),
                        &mut copied,
                    )
                } == 0
                || copied != data.len()
                || unsafe {
                    VirtualProtectEx(
                        process,
                        address,
                        BOOTSTRAP_BYTES,
                        PAGE_READONLY,
                        &mut previous,
                    )
                } == 0
            {
                // The caller terminates the suspended process on any setup failure.
                #[cfg(any(test, feature = "worker-diagnostics"))]
                diagnostic("bootstrap.publish_child_page", "result", 0);
                return Err(UNAVAILABLE);
            }
            return Ok(());
        }
        // Exhausting the bounded list fails closed. Never fall back to a named endpoint.
        #[cfg(any(test, feature = "worker-diagnostics"))]
        diagnostic(
            "bootstrap.address_candidates_exhausted",
            "result",
            CANDIDATES as u32,
        );
        Err(UNAVAILABLE)
    }
}

impl Drop for Reservations {
    fn drop(&mut self) {
        for &address in &self.0 {
            if address != 0 {
                unsafe { VirtualFree(address as *mut c_void, 0, MEM_RELEASE) };
            }
        }
    }
}

pub(super) struct Channel {
    pub(super) tx: Sender,
    pub(super) rx: Receiver,
}

impl Channel {
    pub(super) fn parent(security: &ObjectSecurity) -> Result<Self, Error> {
        Ok(Self {
            tx: Sender(Mailbox::new(FILE_MAP_WRITE, security)?),
            rx: Receiver::new(Mailbox::new(FILE_MAP_READ, security)?),
        })
    }

    #[cfg(all(test, feature = "worker-boundary-probe"))]
    pub(super) fn parent_handles(&self) -> [&OwnedHandle; 6] {
        let tx = &self.tx.0;
        let rx = &self.rx.mailbox;
        [
            &tx.mapping,
            &tx.ready,
            &tx.empty,
            &rx.mapping,
            &rx.ready,
            &rx.empty,
        ]
    }

    pub(super) fn child_handles(
        &self,
        mut duplicate: impl FnMut(&OwnedHandle, u32) -> Result<usize, Error>,
    ) -> Result<[usize; 6], Error> {
        // Child reads controller requests and writes replies. It cannot write the request
        // mapping or signal the controller's ready/empty endpoints on their behalf.
        Ok([
            duplicate(&self.tx.0.mapping, FILE_MAP_READ)?,
            duplicate(&self.tx.0.ready, SYNCHRONIZE)?,
            duplicate(&self.tx.0.empty, EVENT_MODIFY_STATE)?,
            duplicate(&self.rx.mailbox.mapping, FILE_MAP_WRITE)?,
            duplicate(&self.rx.mailbox.ready, EVENT_MODIFY_STATE)?,
            duplicate(&self.rx.mailbox.empty, SYNCHRONIZE)?,
        ])
    }

    pub(super) fn child(locations: &Locations, challenge: u128) -> Result<Self, Error> {
        let mut data = [0; BOOTSTRAP_BYTES];
        let mut selected = None;
        for &address in locations {
            // A candidate may belong to another allocation. Do not touch guard pages
            // (which includes stack growth); our bootstrap is private, exact and read-only.
            if !is_bootstrap_page(address)
                || !read_memory(address as *const c_void, &mut data)
                || data[..16] != challenge.to_le_bytes()
            {
                continue;
            }
            if selected.is_some() {
                return Err(UNAVAILABLE);
            }
            selected = Some(data);
        }
        let data = selected.ok_or(UNAVAILABLE)?;
        let mut handles = [0; 6];
        for (handle, word) in handles.iter_mut().zip(data[16..].chunks_exact(8)) {
            *handle = usize::from_le_bytes(word.try_into().map_err(|_| UNAVAILABLE)?);
        }
        Ok(Self {
            rx: Receiver::new(Mailbox::child(&handles[..3], FILE_MAP_READ)?),
            tx: Sender(Mailbox::child(&handles[3..], FILE_MAP_WRITE)?),
        })
    }
}

struct Mailbox {
    view: View,
    mapping: OwnedHandle,
    ready: OwnedHandle,
    empty: OwnedHandle,
}

impl Mailbox {
    fn new(access: u32, security: &ObjectSecurity) -> Result<Self, Error> {
        // All objects are anonymous and non-inheritable. The parent never exposes a name
        // through which a third-party client could occupy the channel.
        let mapping = own(unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                &security.attributes(),
                PAGE_READWRITE,
                0,
                MAILBOX_BYTES as u32,
                ptr::null(),
            )
        })?;
        let view = View::new(raw(&mapping), MAILBOX_BYTES, access)?;
        let ready = own(unsafe { CreateEventW(&security.attributes(), 0, 0, ptr::null()) })?;
        let empty = own(unsafe { CreateEventW(&security.attributes(), 0, 1, ptr::null()) })?;
        Ok(Self {
            view,
            mapping,
            ready,
            empty,
        })
    }

    fn child(handles: &[usize], access: u32) -> Result<Self, Error> {
        let mapping = duplicate_local(handles[0] as HANDLE, 0, DUPLICATE_SAME_ACCESS)?;
        let view = View::new(raw(&mapping), MAILBOX_BYTES, access)?;
        let ready = duplicate_local(handles[1] as HANDLE, 0, DUPLICATE_SAME_ACCESS)?;
        let empty = duplicate_local(handles[2] as HANDLE, 0, DUPLICATE_SAME_ACCESS)?;
        Ok(Self {
            view,
            mapping,
            ready,
            empty,
        })
    }
}

pub(super) struct Sender(Mailbox);

impl Sender {
    pub(super) fn write_with<E>(
        &mut self,
        input: &[u8],
        wait: impl FnOnce(&OwnedHandle) -> Result<(), E>,
    ) -> Result<usize, E>
    where
        E: From<TransportError>,
    {
        if input.is_empty() {
            return Ok(0);
        }
        wait(&self.0.empty)?;
        let count = input.len().min(MAILBOX_BYTES - LENGTH_BYTES);
        let bytes = (count as u32).to_le_bytes();
        // SAFETY: this process is the sole writer. The receiver's view is read-only and
        // copies through the OS; we never construct references to interprocess shared memory.
        unsafe {
            let data = self.0.view.pointer.as_ptr();
            ptr::copy_nonoverlapping(bytes.as_ptr(), data, LENGTH_BYTES);
            ptr::copy_nonoverlapping(input.as_ptr(), data.add(LENGTH_BYTES), count);
        }
        signal(&self.0.ready)?;
        Ok(count)
    }
}

impl Write for Sender {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        self.write_with(input, child_wait)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) struct Receiver {
    mailbox: Mailbox,
    data: [u8; MAILBOX_BYTES],
    cursor: usize,
    end: usize,
}

impl Receiver {
    fn new(mailbox: Mailbox) -> Self {
        Self {
            mailbox,
            data: [0; MAILBOX_BYTES],
            cursor: 0,
            end: 0,
        }
    }

    pub(super) fn read_with<E>(
        &mut self,
        output: &mut [u8],
        wait: impl FnOnce(&OwnedHandle) -> Result<(), E>,
    ) -> Result<usize, E>
    where
        E: From<TransportError>,
    {
        if output.is_empty() {
            return Ok(0);
        }
        if self.cursor == self.end {
            wait(&self.mailbox.ready)?;
            // Kernel copies to private memory. A compromised sender can mutate during
            // this copy, so validate only the resulting local bytes, never a shared length.
            if !read_memory(self.mailbox.view.pointer.as_ptr().cast(), &mut self.data) {
                return Err(TransportError.into());
            }
            let len = u32::from_le_bytes(self.data[..LENGTH_BYTES].try_into().unwrap()) as usize;
            if len == 0 || len > MAILBOX_BYTES - LENGTH_BYTES {
                return Err(TransportError.into());
            }
            self.cursor = LENGTH_BYTES;
            self.end = LENGTH_BYTES + len;
            signal(&self.mailbox.empty)?;
        }
        let count = output.len().min(self.end - self.cursor);
        output[..count].copy_from_slice(&self.data[self.cursor..self.cursor + count]);
        self.cursor += count;
        Ok(count)
    }
}

impl Read for Receiver {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.read_with(output, child_wait)
    }
}

pub(super) struct TransportError;

impl From<TransportError> for io::Error {
    fn from(_: TransportError) -> Self {
        io::Error::from(io::ErrorKind::BrokenPipe)
    }
}

impl From<TransportError> for Error {
    fn from(_: TransportError) -> Self {
        UNAVAILABLE
    }
}

fn is_bootstrap_page(address: usize) -> bool {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    let queried = unsafe { VirtualQuery(address as *const c_void, &mut info, size) };
    queried == size
        && info.AllocationBase as usize == address
        && info.BaseAddress as usize == address
        && info.State == MEM_COMMIT
        && info.Type == MEM_PRIVATE
        && info.Protect == PAGE_READONLY
        && info.RegionSize >= BOOTSTRAP_BYTES
}

fn read_memory(address: *const c_void, bytes: &mut [u8]) -> bool {
    let mut copied = 0;
    let read = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address,
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            &mut copied,
        )
    };
    read != 0 && copied == bytes.len()
}

fn signal(event: &OwnedHandle) -> Result<(), TransportError> {
    if unsafe { SetEvent(raw(event)) } == 0 {
        return Err(TransportError);
    }
    Ok(())
}

fn child_wait(event: &OwnedHandle) -> io::Result<()> {
    if unsafe { WaitForSingleObject(raw(event), WORKER_WAIT_MS) } != WAIT_OBJECT_0 {
        return Err(TransportError.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_bootstrap_fails_closed_when_all_candidates_are_reserved() {
        let reservations = Reservations::new().unwrap();
        let result = reservations.install(unsafe { GetCurrentProcess() }, 1, [0; 6]);
        assert_eq!(result, Err(UNAVAILABLE));
        for &address in reservations.locations() {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
            assert_eq!(
                unsafe { VirtualQuery(address as *const c_void, &mut info, size) },
                size
            );
            assert_eq!(info.State, MEM_RESERVE);
            assert_eq!(info.AllocationBase as usize, address);
        }
    }
}
