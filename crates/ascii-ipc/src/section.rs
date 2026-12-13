use std::fmt;
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::Duration;

use ascii_core::{
    AlphaMode, Budget, CancellationToken, ColorDescription, PixelChannels, PixelFormat,
    RasterFrameView, RasterOrientation, ValidatedRasterFrameView, validate_raster_frame,
};
use ascii_runtime::{
    ConcurrencyPermit, FrameDescriptor, MemoryPermit, MemoryUsage, ResourceBudget, RuntimeError,
};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    CloseHandle, CompareObjectHandles, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MEM_MAPPED,
    MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY,
    PAGE_READWRITE, SEC_COMMIT, UnmapViewOfFile, VirtualQuery,
};
use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::envelope::valid_request_id;
use crate::handles::MAX_SLOTS;
use crate::peer::{ControllerProcess, owned, require};
use crate::transport::Pipe;

mod retirement;
use crate::{
    Acknowledgement, Client, Envelope, Error, FrameError, FrameSlots, FrameTimestampRange,
    OwnedHost, PROTOCOL_VERSION, Rejection, Response, ServerConnection, Session,
};
pub(crate) use retirement::{RetirementReservation, RetirementWatch};

pub(crate) const FRAME_METADATA_BYTES: usize = 2048;
const ATTACH: &str = "frame.attach";
const MAX_SLOT_BYTES: usize = 64 << 20;
const MAX_SECTION_BYTES: usize = 128 << 20;
const SECTION_HEADER_BYTES: usize = 16;
const COPY_CHUNK: usize = 256 << 10;
const RETIRE_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum SectionError {
    Transport(Error),
    Rejected(Rejection),
    Frame(FrameError),
    Resources(RuntimeError),
    RetirementCapacity,
}

impl fmt::Display for SectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => write!(f, "{error}"),
            Self::Rejected(reason) => write!(f, "frame attachment rejected: {reason:?}"),
            Self::Frame(error) => write!(f, "invalid section frame: {error:?}"),
            Self::Resources(error) => write!(f, "{error}"),
            Self::RetirementCapacity => {
                f.write_str("Windows frame section retirement capacity exhausted")
            }
        }
    }
}

impl std::error::Error for SectionError {}

impl From<Error> for SectionError {
    fn from(error: Error) -> Self {
        Self::Transport(error)
    }
}

impl From<FrameError> for SectionError {
    fn from(error: FrameError) -> Self {
        Self::Frame(error)
    }
}

impl From<RuntimeError> for SectionError {
    fn from(error: RuntimeError) -> Self {
        Self::Resources(error)
    }
}

/// An exact frame layout preset by the trusted assignment owner on both sides. It is not
/// negotiated upward from peer input. Slot extent and section extent are capped independently.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameLayout {
    pool_identity: u64,
    generation: u64,
    slot_count: u32,
    slot_bytes: u64,
    first_timestamp_ns: u64,
    last_timestamp_ns: u64,
}

impl FrameLayout {
    pub fn new(
        pool_identity: u64,
        generation: u64,
        slot_count: u32,
        slot_bytes: u64,
        timestamps: FrameTimestampRange,
    ) -> Result<Self, SectionError> {
        let layout = Self {
            pool_identity,
            generation,
            slot_count,
            slot_bytes,
            first_timestamp_ns: timestamps.first_ns,
            last_timestamp_ns: timestamps.last_ns,
        };
        layout.slots()?;
        Ok(layout)
    }

    fn slot_len(self) -> Result<usize, FrameError> {
        usize::try_from(self.slot_bytes)
            .ok()
            .filter(|&len| (1..=MAX_SLOT_BYTES).contains(&len))
            .ok_or(FrameError::Layout)
    }

    fn logical_len(self) -> Result<usize, FrameError> {
        self.slot_len()?
            .checked_mul(self.slot_count as usize)
            .filter(|&len| len <= MAX_SECTION_BYTES - SECTION_HEADER_BYTES)
            .ok_or(FrameError::Layout)
    }

    fn slots(self) -> Result<FrameSlots, FrameError> {
        FrameSlots::new(
            self.pool_identity,
            self.generation,
            self.slot_count as usize,
            self.slot_len()?,
            self.logical_len()?,
            FrameTimestampRange {
                first_ns: self.first_timestamp_ns,
                last_ns: self.last_timestamp_ns,
            },
        )
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    layout: FrameLayout,
    // This is already a handle in the receiving host, not in the controller. It is sent only
    // on the pipe authenticated as that host, never returned from the job/replay journal.
    handle: usize,
    nonce: [u8; SECTION_HEADER_BYTES],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Control<S> {
    session: S,
    message: ControlMessage,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ControlMessage {
    Ready { nonce: [u8; SECTION_HEADER_BYTES] },
    Release { key: FrameKey },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct FrameKey {
    pool_identity: u64,
    generation: u64,
    slot_id: u32,
    publication_id: u64,
}

impl From<FrameDescriptor> for FrameKey {
    fn from(frame: FrameDescriptor) -> Self {
        Self {
            pool_identity: frame.pool_identity,
            generation: frame.generation,
            slot_id: frame.slot_id,
            publication_id: frame.publication_id,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireFormat {
    Gray8,
    Rgb8,
    Rgba8Straight,
    Rgba8Premultiplied,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireFrame {
    key: FrameKey,
    width: u32,
    height: u32,
    row_stride: u64,
    format: WireFormat,
    byte_length: u64,
    mapped_offset: u64,
    media_timestamp_ns: u64,
}

impl WireFrame {
    // The producer has already checked the full raster against the core contract.
    fn from_validated(frame: FrameDescriptor) -> Self {
        let format = match (frame.format.channels(), frame.color.alpha_mode()) {
            (PixelChannels::Gray, AlphaMode::Opaque) => WireFormat::Gray8,
            (PixelChannels::Rgb, AlphaMode::Opaque) => WireFormat::Rgb8,
            (PixelChannels::Rgba, AlphaMode::Straight) => WireFormat::Rgba8Straight,
            (PixelChannels::Rgba, AlphaMode::Premultiplied) => WireFormat::Rgba8Premultiplied,
            _ => unreachable!("core rejected the raster before encoding"),
        };
        Self {
            key: frame.into(),
            width: frame.width,
            height: frame.height,
            row_stride: frame.row_stride,
            format,
            byte_length: frame.byte_length,
            mapped_offset: frame.mapped_offset,
            media_timestamp_ns: frame.media_timestamp_ns,
        }
    }

    fn descriptor(self) -> FrameDescriptor {
        let (format, alpha) = match self.format {
            WireFormat::Gray8 => (PixelFormat::gray8(), AlphaMode::Opaque),
            WireFormat::Rgb8 => (PixelFormat::rgb8(), AlphaMode::Opaque),
            WireFormat::Rgba8Straight => (PixelFormat::rgba8(), AlphaMode::Straight),
            WireFormat::Rgba8Premultiplied => (PixelFormat::rgba8(), AlphaMode::Premultiplied),
        };
        FrameDescriptor {
            pool_identity: self.key.pool_identity,
            generation: self.key.generation,
            slot_id: self.key.slot_id,
            publication_id: self.key.publication_id,
            width: self.width,
            height: self.height,
            row_stride: self.row_stride,
            format,
            color: ColorDescription::srgb(alpha),
            orientation: RasterOrientation::TopDown,
            byte_length: self.byte_length,
            mapped_offset: self.mapped_offset,
            media_timestamp_ns: self.media_timestamp_ns,
        }
    }
}

fn section_extent(layout: FrameLayout) -> Result<usize, FrameError> {
    let logical = layout
        .logical_len()?
        .checked_add(SECTION_HEADER_BYTES)
        .ok_or(FrameError::Layout)?;
    let mut info = SYSTEM_INFO::default();
    // SAFETY: This is a writable local structure of the documented type.
    unsafe { GetSystemInfo(&mut info) };
    let page = info.dwPageSize as usize;
    if !page.is_power_of_two() {
        return Err(FrameError::Layout);
    }
    logical
        .checked_next_multiple_of(page)
        .filter(|&extent| extent <= MAX_SECTION_BYTES)
        .ok_or(FrameError::Layout)
}

struct MappedView {
    address: MEMORY_MAPPED_VIEW_ADDRESS,
    extent: usize,
}

impl MappedView {
    fn map(section: HANDLE, extent: usize, writable: bool) -> Result<Self, SectionError> {
        // SAFETY: Windows validates the section and maps offset zero with a nonzero policy size.
        let address = unsafe {
            MapViewOfFile(
                section,
                if writable {
                    FILE_MAP_WRITE
                } else {
                    FILE_MAP_READ
                },
                0,
                0,
                extent,
            )
        };
        if address.Value.is_null() {
            return Err(Error::Io(io::Error::last_os_error()).into());
        }
        let view = Self { address, extent };
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: The view is still mapped, and `info` is live and writable.
        let written = unsafe { VirtualQuery(view.address.Value, &mut info, size_of_val(&info)) };
        if written != size_of_val(&info)
            || info.BaseAddress != view.address.Value
            || info.AllocationBase != view.address.Value
            || info.RegionSize != extent
            || info.State != MEM_COMMIT
            || info.Type != MEM_MAPPED
            || info.Protect
                != if writable {
                    PAGE_READWRITE
                } else {
                    PAGE_READONLY
                }
        {
            return Err(FrameError::InvalidExtent.into());
        }
        Ok(view)
    }

    fn checked_ptr(&self, offset: usize, size: usize) -> Result<*mut u8, FrameError> {
        if offset.checked_add(size).is_none_or(|end| end > self.extent) {
            return Err(FrameError::InvalidExtent);
        }
        Ok(self.address.Value.cast::<u8>().wrapping_add(offset))
    }

    fn write(
        &mut self,
        offset: usize,
        pixels: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<(), FrameError> {
        let target = self.checked_ptr(offset, pixels.len())?;
        for (i, chunk) in pixels.chunks(COPY_CHUNK).enumerate() {
            checkpoint(cancellation)?;
            // SAFETY: The span fits this exclusively written mapping; source is private Rust
            // storage and the peer has read-only access. No mapping-backed Rust reference exists.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    chunk.as_ptr(),
                    target.add(i * COPY_CHUNK),
                    chunk.len(),
                )
            };
        }
        checkpoint(cancellation)
    }

    fn snapshot(
        &self,
        offset: usize,
        dst: &mut [u8],
        cancellation: &CancellationToken,
    ) -> Result<(), SectionError> {
        let source = self.checked_ptr(offset, dst.len())?;
        for (i, chunk) in dst.chunks_mut(COPY_CHUNK).enumerate() {
            checkpoint(cancellation)?;
            let mut count = 0;
            // SAFETY: The kernel copies from our own live read-only view into this exclusive
            // initialized scratch span. It can return partial copy/failure. No Rust pointer is
            // dereferenced against mutable shared pages, and no peer process access is requested.
            require(unsafe {
                ReadProcessMemory(
                    GetCurrentProcess(),
                    source.wrapping_add(i * COPY_CHUNK).cast(),
                    chunk.as_mut_ptr().cast(),
                    chunk.len(),
                    &mut count,
                )
            })?;
            if count != chunk.len() {
                return Err(FrameError::InvalidExtent.into());
            }
        }
        checkpoint(cancellation)?;
        Ok(())
    }
}

impl Drop for MappedView {
    fn drop(&mut self) {
        // SAFETY: This is the address returned by MapViewOfFile, uniquely owned by `self`.
        unsafe { UnmapViewOfFile(self.address) };
    }
}

fn checkpoint(cancellation: &CancellationToken) -> Result<(), FrameError> {
    if cancellation.is_cancelled() {
        Err(FrameError::Raster(ascii_core::Error::Cancelled))
    } else {
        Ok(())
    }
}

fn validate_pixels<'a>(
    frame: FrameDescriptor,
    pixels: &'a [u8],
    budget: &Budget,
    cancellation: &CancellationToken,
) -> Result<ValidatedRasterFrameView<'a>, FrameError> {
    if usize::try_from(frame.byte_length).ok() != Some(pixels.len()) {
        return Err(FrameError::InvalidExtent);
    }
    let stride = usize::try_from(frame.row_stride).map_err(|_| FrameError::InvalidExtent)?;
    let view = validate_raster_frame(
        RasterFrameView::new(
            frame.width,
            frame.height,
            stride,
            frame.format,
            frame.color,
            frame.orientation,
            pixels,
        ),
        budget,
        cancellation,
    )
    .map_err(FrameError::Raster)?;
    if view.required_extent() != pixels.len() {
        return Err(FrameError::InvalidExtent);
    }
    Ok(view)
}

struct ProducerStorage {
    view: MappedView,
    charge: MemoryPermit,
}

struct PendingFrame {
    descriptor: FrameDescriptor,
    _output: ConcurrencyPermit,
}

/// A controller-side section and the private host entitled to use it. An attach consumes its
/// authenticated connection; it is not a multiplexed command channel. Call from a dedicated
/// I/O owner, not a native callback. Each published slot holds its output permit until release.
pub struct FrameSender<'pipe> {
    conn: Option<ServerConnection<'pipe>>,
    host: Option<OwnedHost>,
    storage: Option<ProducerStorage>,
    retirement: Option<RetirementReservation>,
    slots: FrameSlots,
    pending: [Option<PendingFrame>; MAX_SLOTS],
    resources: ResourceBudget,
    budget: Budget,
}

impl<'pipe> ServerConnection<'pipe> {
    /// Receives a generation-bound `frame.attach` on this authenticated connection. Only the
    /// exact live kernel process in `host` can attach. On successful authorization the private
    /// host is taken from `host`; if handoff becomes ambiguous it is retired, never reused.
    pub fn attach_frames(
        mut self,
        host: &mut Option<OwnedHost>,
        layout: FrameLayout,
        resources: &ResourceBudget,
        budget: Budget,
    ) -> Result<FrameSender<'pipe>, SectionError> {
        let request = self.frame_attach_request()?;
        let id = request.request_id.as_str();
        if !valid_request_id(id) {
            return Err(Error::InvalidFrame.into());
        }
        let same_host = host.as_ref().is_some_and(|host| {
            // SAFETY: Both handles are live, pinned process objects. No lookup or comparison by PID.
            unsafe {
                CompareObjectHandles(
                    self.frame_peer().as_handle().as_raw_handle(),
                    host.process_handle().as_raw_handle(),
                ) != 0
            }
        });
        let rejection = if request.protocol_version != PROTOCOL_VERSION {
            Some(Rejection::Version)
        } else if request.session_id != self.frame_session().id() {
            Some(Rejection::Session)
        } else if !same_host || request.operation != ATTACH {
            Some(Rejection::Unauthorized)
        } else if request.generation != layout.generation {
            Some(Rejection::StaleGeneration)
        } else if request.expected_revision.is_some()
            || serde_json::from_value::<FrameLayout>(request.payload).ok() != Some(layout)
        {
            Some(Rejection::InvalidPayload)
        } else {
            None
        };
        if let Some(reason) = rejection {
            self.deny_frames(id, reason)?;
            return Err(SectionError::Rejected(reason));
        }
        self.frame_peer().ensure_alive()?;
        let slots = layout.slots()?;
        let extent = section_extent(layout)?;
        let charge = resources.try_reserve_memory(MemoryUsage::new(extent as u64, 0))?;
        let retirement = RetirementReservation::reserve()?;
        // SAFETY: An unnamed, non-inheritable, committed paging-file section owned by us. It is
        // not executable, does not refer to a user file and is not discoverable by a public name.
        let section = owned(unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE | SEC_COMMIT,
                0,
                extent as u32,
                null(),
            )
        })?;
        let mut view = MappedView::map(section.as_raw_handle(), extent, true)?;
        let mut nonce = [0; SECTION_HEADER_BYTES];
        getrandom::fill(&mut nonce).map_err(|_| Error::EntropyUnavailable)?;
        view.write(0, &nonce, &CancellationToken::new())?;
        self.accept_frames_request(id)?;
        let mut sender = FrameSender {
            conn: Some(self),
            host: host.take(),
            storage: Some(ProducerStorage { view, charge }),
            retirement: Some(retirement),
            slots,
            pending: std::array::from_fn(|_| None),
            resources: resources.clone(),
            budget,
        };
        let transfer = sender.transfer(&section, layout, nonce);
        drop(section);
        if let Err(error) = transfer {
            sender.disconnect()?;
            return Err(error);
        }
        // The original section handle remains live through the authenticated Ready receipt.
        Ok(sender)
    }
}

impl FrameSender<'_> {
    fn transfer(
        &mut self,
        section: &OwnedHandle,
        layout: FrameLayout,
        nonce: [u8; SECTION_HEADER_BYTES],
    ) -> Result<(), SectionError> {
        let connection = self.conn.as_mut().ok_or(Error::Disconnected)?;
        connection.frame_peer().ensure_alive()?;
        let host = self.host.as_ref().ok_or(Error::Disconnected)?;
        let mut remote: HANDLE = null_mut();
        // SAFETY: The destination is the exact verified owned child. The controller-owned source
        // handle stays live through duplication and receipt. The result is owned by the child;
        // never wrap it as a local handle or try to close its numeric value in that process.
        require(unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                section.as_raw_handle(),
                host.process_handle().as_raw_handle(),
                &mut remote,
                FILE_MAP_READ,
                0,
                0,
            )
        })?;
        connection.frame_send(&Offer {
            layout,
            handle: remote as usize,
            nonce,
        })?;
        let Control { session, message }: Control<String> = connection.frame_receive()?;
        if session != connection.frame_session().id()
            || !matches!(message, ControlMessage::Ready { nonce: returned } if returned == nonce)
        {
            return Err(Error::InvalidFrame.into());
        }
        Ok(())
    }

    /// Used by the I/O owner while idle to observe disconnect without consuming a release.
    pub fn check_connection(&mut self) -> Result<(), SectionError> {
        let link = self
            .conn
            .as_ref()
            .ok_or(Error::Disconnected)?
            .frame_check_link();
        if let Err(error) = link {
            self.disconnect()?;
            return Err(error.into());
        }
        Ok(())
    }

    pub fn publish(
        &mut self,
        frame: FrameDescriptor,
        pixels: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<(), SectionError> {
        self.check_connection()?;
        let connection = self.conn.as_mut().ok_or(Error::Disconnected)?;
        let storage = self.storage.as_mut().ok_or(Error::Disconnected)?;
        let _cpu = self.resources.try_acquire_cpu()?;
        validate_pixels(frame, pixels, &self.budget, cancellation)?;
        let output = self.resources.try_acquire_output()?;
        self.slots.publish(frame)?;
        let span = self.slots.published_span(&frame)?;
        let sent = storage
            .view
            .write(SECTION_HEADER_BYTES + span.start, pixels, cancellation)
            .map_err(SectionError::from)
            .and_then(|()| {
                connection
                    .frame_send(&WireFrame::from_validated(frame))
                    .map_err(SectionError::from)
            });
        if let Err(error) = sent {
            self.disconnect()?;
            return Err(error);
        }
        self.pending[frame.slot_id as usize] = Some(PendingFrame {
            descriptor: frame,
            _output: output,
        });
        Ok(())
    }

    /// Waits at most one framed I/O interval for an authenticated release of an exact publication.
    /// Invalid, stale, or duplicate releases retire the channel. A valid one alone permits reuse.
    pub fn receive_release(&mut self) -> Result<FrameDescriptor, SectionError> {
        if self.conn.is_none() {
            return Err(FrameError::Disconnected.into());
        }
        if self.pending.iter().all(Option::is_none) {
            return Err(FrameError::InvalidState.into());
        }
        let result = self.reclaim();
        if result.is_err() {
            self.disconnect()?;
        }
        result
    }

    fn reclaim(&mut self) -> Result<FrameDescriptor, SectionError> {
        let connection = self.conn.as_mut().ok_or(Error::Disconnected)?;
        let Control { session, message }: Control<String> = connection.frame_receive()?;
        let ControlMessage::Release { key } = message else {
            return Err(Error::InvalidFrame.into());
        };
        if session != connection.frame_session().id() {
            return Err(Error::UnauthorizedPeer.into());
        }
        let pending = self
            .pending
            .get_mut(key.slot_id as usize)
            .ok_or(FrameError::InvalidSlot)?;
        let descriptor = pending.as_ref().ok_or(FrameError::InvalidState)?.descriptor;
        if FrameKey::from(descriptor) != key {
            return Err(FrameError::StaleOwner.into());
        }
        self.slots.consume_snapshot(&descriptor)?;
        self.slots.release(&descriptor)?;
        self.slots.acknowledge_release(&descriptor)?;
        drop(pending.take());
        Ok(descriptor)
    }

    /// Retires this section generation. Never duplicate-close an untrusted numeric handle.
    /// The private job closes before a bounded wait for the root. A retirement timeout is
    /// reported even though the section and connection are already permanently invalidated.
    pub fn disconnect(&mut self) -> Result<(), SectionError> {
        self.disconnect_with_timeout(RETIRE_GRACE)
    }

    fn disconnect_with_timeout(&mut self, timeout: Duration) -> Result<(), SectionError> {
        self.slots.disconnect();
        self.pending.fill_with(|| None);
        let Some(mut connection) = self.conn.take() else {
            return Ok(());
        };
        let host = self
            .host
            .take()
            .expect("an active frame connection owns its verified host");
        let ProducerStorage { view, charge } = self
            .storage
            .take()
            .expect("an active frame connection owns its section");
        let reservation = self
            .retirement
            .take()
            .expect("an active section reserved retirement capacity");
        drop(view);
        connection
            .retire_frame_host(host, charge, reservation, timeout)
            .map_err(SectionError::from)
    }
}

impl Drop for FrameSender<'_> {
    fn drop(&mut self) {
        let _ = self.disconnect();
    }
}

struct ReceiverStorage {
    view: MappedView,
    scratch: Vec<u8>,
    _charge: MemoryPermit,
}

/// Host-side read-only view and reusable private snapshot. Neither is shared with Rust code
/// outside this I/O owner, except the bounded snapshot borrow in `FrameLease`.
pub struct FrameReceiver<'owner> {
    pipe: Option<Pipe>,
    owner: &'owner ControllerProcess,
    session: Session,
    storage: Option<ReceiverStorage>,
    slots: FrameSlots,
    resources: ResourceBudget,
    budget: Budget,
}

impl<'owner> Client<'owner> {
    /// Consumes the authenticated command client and attaches the expected frame layout. The
    /// launcher's trusted controller handle has query/synchronize rights, not duplicate rights.
    pub fn attach_frames(
        self,
        request_id: String,
        layout: FrameLayout,
        resources: &ResourceBudget,
        budget: Budget,
    ) -> Result<FrameReceiver<'owner>, SectionError> {
        if !valid_request_id(&request_id) {
            return Err(Error::InvalidFrame.into());
        }
        let slots = layout.slots()?;
        let extent = section_extent(layout)?;
        let scratch_len = layout
            .slot_len()?
            .min(usize::try_from(budget.max_raster_bytes()).unwrap_or(usize::MAX));
        let charge = resources.try_reserve_memory(MemoryUsage::new(scratch_len as u64, 0))?;
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(scratch_len)
            .map_err(|_| RuntimeError::AllocationFailed)?;
        scratch.resize(scratch_len, 0);
        let (mut pipe, owner, session) = self.into_frame_parts()?;
        let payload = serde_json::to_value(layout).map_err(Error::Json)?;
        let request = Envelope {
            protocol_version: PROTOCOL_VERSION,
            session_id: session.id().into(),
            request_id,
            generation: layout.generation,
            operation: ATTACH.into(),
            expected_revision: None,
            payload,
        };
        owner.ensure_alive()?;
        pipe.send(&request)?;
        match pipe.receive_limited(FRAME_METADATA_BYTES, |_| owner.ensure_alive())? {
            Response::Ack {
                request_id,
                acknowledgement,
            } if request_id == request.request_id => match acknowledgement {
                Acknowledgement::Accepted { replayed: false } => {}
                Acknowledgement::Rejected { reason } => return Err(SectionError::Rejected(reason)),
                _ => return Err(Error::InvalidFrame.into()),
            },
            _ => return Err(Error::InvalidFrame.into()),
        }
        let offer: Offer = pipe.receive_limited(FRAME_METADATA_BYTES, |_| owner.ensure_alive())?;
        // A trusted, already process-verified controller on this channel transfers one handle it
        // duplicated into this process. Do not adopt numbers from a general command response.
        let remote = offer.handle as HANDLE;
        if offer.layout != layout {
            return Err(FrameError::StaleOwner.into());
        }
        let view = MappedView::map(remote, extent, false)?;
        let mut nonce = [0; SECTION_HEADER_BYTES];
        view.snapshot(0, &mut nonce, &CancellationToken::new())?;
        if offer.nonce != nonce {
            return Err(Error::InvalidFrame.into());
        }
        // SAFETY: The exact trusted controller transferred this handle into our process, the
        // mapped section contains this offer's fresh nonce, and only this owner closes it.
        // On mismatches leave an unknown numeric handle untouched; the controller retires us.
        require(unsafe { CloseHandle(remote) })?;
        pipe.send(&Control {
            session: session.id(),
            message: ControlMessage::Ready { nonce },
        })?;
        Ok(FrameReceiver {
            pipe: Some(pipe),
            owner,
            session,
            storage: Some(ReceiverStorage {
                view,
                scratch,
                _charge: charge,
            }),
            slots,
            resources: resources.clone(),
            budget,
        })
    }
}

impl<'owner> FrameReceiver<'owner> {
    pub fn receive_frame<'lease>(
        &'lease mut self,
        cancellation: &CancellationToken,
    ) -> Result<FrameLease<'lease, 'owner>, SectionError> {
        if self.pipe.is_none() {
            return Err(FrameError::Disconnected.into());
        }
        let output = self.resources.try_acquire_output()?;
        match self.copy_frame(cancellation) {
            Ok(descriptor) => Ok(FrameLease {
                owner: self,
                descriptor,
                released: false,
                _output: output,
            }),
            Err(error) => {
                self.disconnect();
                Err(error)
            }
        }
    }

    fn copy_frame(
        &mut self,
        cancellation: &CancellationToken,
    ) -> Result<FrameDescriptor, SectionError> {
        checkpoint(cancellation)?;
        let pipe = self.pipe.as_mut().ok_or(Error::Disconnected)?;
        let frame: WireFrame =
            pipe.receive_limited(FRAME_METADATA_BYTES, |_| self.owner.ensure_alive())?;
        let descriptor = frame.descriptor();
        self.slots.publish(descriptor)?;
        let span = self.slots.published_span(&descriptor)?;
        let storage = self.storage.as_mut().ok_or(Error::Disconnected)?;
        let scratch = storage
            .scratch
            .get_mut(..span.len())
            .ok_or(FrameError::InvalidExtent)?;
        let _cpu = self.resources.try_acquire_cpu()?;
        validate_pixels(descriptor, scratch, &self.budget, cancellation)?; // metadata-only before any mapping read
        storage
            .view
            .snapshot(SECTION_HEADER_BYTES + span.start, scratch, cancellation)?;
        self.owner.ensure_alive()?;
        pipe.readable()?; // Observe a broken pipe without consuming a queued publication.
        self.slots.consume_snapshot(&descriptor)?;
        Ok(descriptor)
    }

    /// Used by a host I/O owner while idle. Do not call from a native callback.
    pub fn check_connection(&mut self) -> Result<(), SectionError> {
        let link = self.owner.ensure_alive().and_then(|()| {
            self.pipe
                .as_ref()
                .ok_or(Error::Disconnected)?
                .readable()
                .map(|_| ())
        });
        if let Err(error) = link {
            self.disconnect();
            return Err(error.into());
        }
        Ok(())
    }

    /// Permanently invalidates this generation and closes the local mapping and connection.
    pub fn disconnect(&mut self) {
        self.slots.disconnect();
        drop(self.pipe.take());
        drop(self.storage.take());
    }
}

/// A bounded private CPU snapshot. The originating shared pages are never exposed to callers
/// or handed to a GPU. Release only after consumers finish; device integration must keep its
/// own upload resources/fences alive, and must not acknowledge early if device use retains input.
#[must_use = "explicitly release completed frames; abandoning a lease disconnects the section"]
pub struct FrameLease<'lease, 'owner> {
    owner: &'lease mut FrameReceiver<'owner>,
    descriptor: FrameDescriptor,
    released: bool,
    _output: ConcurrencyPermit,
}

impl FrameLease<'_, '_> {
    pub const fn descriptor(&self) -> FrameDescriptor {
        self.descriptor
    }

    pub fn raster(
        &mut self,
        cancellation: &CancellationToken,
    ) -> Result<ValidatedRasterFrameView<'_>, SectionError> {
        self.owner.check_connection()?;
        let len =
            usize::try_from(self.descriptor.byte_length).map_err(|_| FrameError::InvalidExtent)?;
        let storage = self.owner.storage.as_ref().ok_or(Error::Disconnected)?;
        Ok(validate_pixels(
            self.descriptor,
            &storage.scratch[..len],
            &self.owner.budget,
            cancellation,
        )?)
    }

    pub fn release(mut self) -> Result<(), SectionError> {
        self.owner.owner.ensure_alive()?;
        self.owner.slots.release(&self.descriptor)?;
        self.owner
            .pipe
            .as_mut()
            .ok_or(Error::Disconnected)?
            .send(&Control {
                session: self.owner.session.id(),
                message: ControlMessage::Release {
                    key: self.descriptor.into(),
                },
            })?;
        self.owner.slots.acknowledge_release(&self.descriptor)?;
        self.released = true;
        Ok(())
    }
}

impl Drop for FrameLease<'_, '_> {
    fn drop(&mut self) {
        if !self.released {
            self.owner.disconnect();
        }
    }
}

#[cfg(test)]
mod tests;
