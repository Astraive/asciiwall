use ascii_core::{
    Budget, CancellationToken, RasterFrameView, ValidatedRasterFrameView, validate_raster_frame,
};
use ascii_runtime::{FrameDescriptor, SlotState};

pub(crate) const MAX_SLOTS: usize = 3;

#[derive(Clone, Copy, Debug)]
pub struct FrameTimestampRange {
    pub first_ns: u64,
    pub last_ns: u64,
}

#[derive(Debug)]
pub enum FrameError {
    Layout,
    Disconnected,
    StaleOwner,
    InvalidSlot,
    InvalidState,
    InvalidExtent,
    InvalidTimestamp,
    Raster(ascii_core::Error),
}

#[derive(Clone, Copy)]
struct Slot {
    state: SlotState,
    last_publication: u64,
    published: Option<FrameDescriptor>,
}

impl Slot {
    const EMPTY: Self = Self {
        state: SlotState::Free,
        last_publication: 0,
        published: None,
    };
}

/// Receiver-side access gate for a provisioned immutable view. It never takes a pointer, OS
/// handle, or mapped extent from a wire descriptor as authority. Callers must provide the *actual*
/// provisioned region; a writable mapping owned by another process is not a Rust `&[u8]`.
///
/// Presentation using a GPU must not acknowledge a release until device completion. With a CPU
/// snapshot, the mutable borrow of this gate lasts at least as long as the returned raster view.
/// A stale connection must close its mapping and drop this gate, not recycle either in place.
pub struct FrameSlots {
    pool_identity: u64,
    generation: u64,
    slots: [Slot; MAX_SLOTS],
    slot_count: usize,
    slot_bytes: usize,
    mapped_len: usize,
    timestamps: FrameTimestampRange,
    connected: bool,
}

impl FrameSlots {
    pub fn new(
        pool_identity: u64,
        generation: u64,
        slot_count: usize,
        slot_bytes: usize,
        mapped_len: usize,
        timestamps: FrameTimestampRange,
    ) -> Result<Self, FrameError> {
        if pool_identity == 0
            || generation == 0
            || !(1..=MAX_SLOTS).contains(&slot_count)
            || slot_bytes == 0
            || timestamps.first_ns > timestamps.last_ns
            || mapped_len > isize::MAX as usize
            || slot_count
                .checked_mul(slot_bytes)
                .is_none_or(|extent| extent > mapped_len)
        {
            return Err(FrameError::Layout);
        }
        Ok(Self {
            pool_identity,
            generation,
            slots: [Slot::EMPTY; MAX_SLOTS],
            slot_count,
            slot_bytes,
            mapped_len,
            timestamps,
            connected: true,
        })
    }

    /// Records a publication from the authenticated owner; bounds are checked before recording it.
    pub fn publish(&mut self, descriptor: FrameDescriptor) -> Result<(), FrameError> {
        let index = self.check_owner(&descriptor)?;
        self.extent(index, &descriptor)?;
        if !(self.timestamps.first_ns..=self.timestamps.last_ns)
            .contains(&descriptor.media_timestamp_ns)
        {
            return Err(FrameError::InvalidTimestamp);
        }
        let slot = &mut self.slots[index];
        if slot.state != SlotState::Free || descriptor.publication_id <= slot.last_publication {
            return Err(FrameError::InvalidState);
        }
        slot.last_publication = descriptor.publication_id;
        slot.published = Some(descriptor);
        slot.state = SlotState::Published;
        Ok(())
    }

    /// Validates the exact recorded descriptor and its pixel geometry before returning any bytes.
    pub fn consume<'a>(
        &'a mut self,
        descriptor: &FrameDescriptor,
        region: &'a [u8],
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<ValidatedRasterFrameView<'a>, FrameError> {
        let index = self.check_owner(descriptor)?;
        let span = self.extent(index, descriptor)?;
        if region.len() != self.mapped_len {
            return Err(FrameError::InvalidExtent);
        }
        let slot = &mut self.slots[index];
        if slot.state != SlotState::Published || slot.published.as_ref() != Some(descriptor) {
            return Err(FrameError::InvalidState);
        }
        let bytes = region.get(span).ok_or(FrameError::InvalidExtent)?;
        let stride =
            usize::try_from(descriptor.row_stride).map_err(|_| FrameError::InvalidExtent)?;
        let view = validate_raster_frame(
            RasterFrameView::new(
                descriptor.width,
                descriptor.height,
                stride,
                descriptor.format,
                descriptor.color,
                descriptor.orientation,
                bytes,
            ),
            budget,
            cancellation,
        )
        .map_err(FrameError::Raster)?;
        if view.required_extent() != bytes.len() {
            return Err(FrameError::InvalidExtent);
        }
        slot.state = SlotState::Consumed;
        Ok(view)
    }

    #[cfg(windows)]
    pub(crate) fn published_span(
        &mut self,
        descriptor: &FrameDescriptor,
    ) -> Result<std::ops::Range<usize>, FrameError> {
        let index = self.check_owner(descriptor)?;
        self.slot_in_state(descriptor, SlotState::Published)?;
        self.extent(index, descriptor)
    }

    #[cfg(windows)]
    pub(crate) fn consume_snapshot(
        &mut self,
        descriptor: &FrameDescriptor,
    ) -> Result<(), FrameError> {
        self.slot_in_state(descriptor, SlotState::Published)?.state = SlotState::Consumed;
        Ok(())
    }

    /// Records completion of a consumer, but leaves the slot unavailable to the producer.
    pub fn release(&mut self, descriptor: &FrameDescriptor) -> Result<(), FrameError> {
        let slot = self.slot_in_state(descriptor, SlotState::Consumed)?;
        slot.state = SlotState::Released;
        Ok(())
    }

    /// Records acknowledgement of the release for this exact publication before allowing reuse.
    pub fn acknowledge_release(&mut self, descriptor: &FrameDescriptor) -> Result<(), FrameError> {
        let slot = self.slot_in_state(descriptor, SlotState::Released)?;
        slot.state = SlotState::Free;
        slot.published = None;
        Ok(())
    }

    /// Logical invalidation is permanent; the OS owner must close the associated mapping too.
    pub fn disconnect(&mut self) {
        self.connected = false;
        self.slots.fill(Slot::EMPTY);
    }

    fn check_owner(&self, descriptor: &FrameDescriptor) -> Result<usize, FrameError> {
        if !self.connected {
            return Err(FrameError::Disconnected);
        }
        if descriptor.pool_identity != self.pool_identity
            || descriptor.generation != self.generation
        {
            return Err(FrameError::StaleOwner);
        }
        let index = descriptor.slot_id as usize;
        if index >= self.slot_count {
            return Err(FrameError::InvalidSlot);
        }
        Ok(index)
    }

    fn extent(
        &self,
        index: usize,
        descriptor: &FrameDescriptor,
    ) -> Result<std::ops::Range<usize>, FrameError> {
        let offset = index
            .checked_mul(self.slot_bytes)
            .ok_or(FrameError::InvalidExtent)?;
        let length =
            usize::try_from(descriptor.byte_length).map_err(|_| FrameError::InvalidExtent)?;
        let end = offset
            .checked_add(length)
            .ok_or(FrameError::InvalidExtent)?;
        if descriptor.mapped_offset != offset as u64
            || length == 0
            || length > self.slot_bytes
            || end > self.mapped_len
        {
            return Err(FrameError::InvalidExtent);
        }
        Ok(offset..end)
    }

    fn slot_in_state(
        &mut self,
        descriptor: &FrameDescriptor,
        state: SlotState,
    ) -> Result<&mut Slot, FrameError> {
        let index = self.check_owner(descriptor)?;
        let slot = &mut self.slots[index];
        if slot.state != state || slot.published.as_ref() != Some(descriptor) {
            return Err(FrameError::InvalidState);
        }
        Ok(slot)
    }
}
