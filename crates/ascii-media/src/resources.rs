use std::sync::{
    Arc,
    atomic::{AtomicU32, AtomicU64, Ordering},
};

use ascii_core::{BudgetKind, Error};

/// Shared memory and concurrency ceilings for media decoding.
///
/// Clone one value across image decodes and clip parses in the same job or process.
/// Retained image pixels and clips remain charged until their owners are dropped.
/// The concurrency ceiling applies to image decodes; clip parsing uses the memory ledger.
#[derive(Clone, Debug)]
pub struct DecodeResources {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    max_active_decodes: u32,
    max_cpu_bytes: u64,
    active_decodes: AtomicU32,
    cpu_bytes: AtomicU64,
}

impl DecodeResources {
    /// Creates a shared decode ledger with explicit concurrent-job and CPU-memory ceilings.
    #[must_use]
    pub fn new(max_active_decodes: u32, max_cpu_bytes: u64) -> Self {
        Self {
            shared: Arc::new(Shared {
                max_active_decodes,
                max_cpu_bytes,
                active_decodes: AtomicU32::new(0),
                cpu_bytes: AtomicU64::new(0),
            }),
        }
    }

    /// Returns the number of active decodes sharing this ledger.
    #[must_use]
    pub fn active_decodes(&self) -> u32 {
        self.shared.active_decodes.load(Ordering::Acquire)
    }

    /// Returns bytes currently reserved by active operations and retained outputs.
    #[must_use]
    pub fn cpu_bytes_in_use(&self) -> u64 {
        self.shared.cpu_bytes.load(Ordering::Acquire)
    }

    pub(crate) fn try_acquire_decode(&self) -> Result<DecodePermit, Error> {
        let mut active = self.shared.active_decodes.load(Ordering::Acquire);
        loop {
            if active >= self.shared.max_active_decodes {
                return Err(Error::BudgetExceeded(BudgetKind::DecodeConcurrency));
            }
            match self.shared.active_decodes.compare_exchange_weak(
                active,
                active.checked_add(1).ok_or(Error::SizeOverflow)?,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(DecodePermit(Arc::clone(&self.shared))),
                Err(observed) => active = observed,
            }
        }
    }

    pub(crate) fn try_reserve_memory(&self, bytes: u64) -> Result<MemoryPermit, Error> {
        let mut used = self.shared.cpu_bytes.load(Ordering::Acquire);
        loop {
            let next = used.checked_add(bytes).ok_or(Error::SizeOverflow)?;
            if next > self.shared.max_cpu_bytes {
                return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
            }
            match self.shared.cpu_bytes.compare_exchange_weak(
                used,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(MemoryPermit {
                        shared: Arc::clone(&self.shared),
                        bytes,
                    });
                }
                Err(observed) => used = observed,
            }
        }
    }
}

/// A reservation for temporary or retained media storage.
#[derive(Debug)]
pub(crate) struct MemoryPermit {
    shared: Arc<Shared>,
    bytes: u64,
}

impl MemoryPermit {
    pub(crate) const fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(crate) fn split(&mut self, bytes: u64) -> Self {
        assert!(bytes <= self.bytes);
        self.bytes -= bytes;
        Self {
            shared: Arc::clone(&self.shared),
            bytes,
        }
    }
}

impl Drop for MemoryPermit {
    fn drop(&mut self) {
        let previous = self
            .shared
            .cpu_bytes
            .fetch_sub(self.bytes, Ordering::AcqRel);
        debug_assert!(previous >= self.bytes, "decoder memory permit underflow");
    }
}

#[derive(Debug)]
pub(crate) struct DecodePermit(Arc<Shared>);

impl Drop for DecodePermit {
    fn drop(&mut self) {
        let previous = self.0.active_decodes.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "decoder concurrency permit underflow");
    }
}
/// Allocates a vector with precisely the requested logical capacity.
///
/// Callers must reserve `Layout::array::<T>(capacity).size()` before calling this when
/// the allocation belongs to a shared budget, and must never grow the returned vector.
pub(crate) fn exact_vec<T>(capacity: usize) -> Result<Vec<T>, ()> {
    if capacity == 0 {
        return Ok(Vec::new());
    }
    let layout = std::alloc::Layout::array::<T>(capacity).map_err(|_| ())?;
    if layout.size() == 0 {
        return Err(());
    }
    // SAFETY: layout is valid and nonzero. The pointer is checked before ownership is
    // transferred to a Vec using the same allocator, alignment, and exact capacity.
    let pointer = unsafe { std::alloc::alloc(layout) }.cast::<T>();
    if pointer.is_null() {
        return Err(());
    }
    // SAFETY: the allocation has space for `capacity` T values; length zero means no
    // uninitialized value is read or dropped, including on partial initialization.
    Ok(unsafe { Vec::from_raw_parts(pointer, 0, capacity) })
}

#[cfg(test)]
mod tests {
    use super::DecodeResources;
    use ascii_core::{BudgetKind, Error};

    #[test]
    fn reservations_are_shared_and_release_on_drop() {
        let resources = DecodeResources::new(1, 8);
        let other_handle = resources.clone();
        let decode = resources.try_acquire_decode().unwrap();
        assert_eq!(other_handle.active_decodes(), 1);
        assert!(matches!(
            other_handle.try_acquire_decode(),
            Err(Error::BudgetExceeded(BudgetKind::DecodeConcurrency))
        ));

        let memory = resources.try_reserve_memory(8).unwrap();
        assert_eq!(other_handle.cpu_bytes_in_use(), 8);
        assert!(matches!(
            other_handle.try_reserve_memory(1),
            Err(Error::BudgetExceeded(BudgetKind::RasterBytes))
        ));
        drop(memory);
        drop(decode);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }

    #[test]
    fn exact_vector_handles_layout_and_partial_initialization() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[repr(align(64))]
        struct Tracked(Arc<AtomicUsize>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let mut values = super::exact_vec::<Tracked>(3).unwrap();
        assert_eq!(values.capacity(), 3);
        assert_eq!((values.as_ptr() as usize) % 64, 0);
        values.push(Tracked(Arc::clone(&drops)));
        values.push(Tracked(Arc::clone(&drops)));
        drop(values);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert!(super::exact_vec::<u64>(usize::MAX).is_err());
        assert!(super::exact_vec::<()>(1).is_err());
        assert_eq!(super::exact_vec::<u8>(0).unwrap().capacity(), 0);
    }
}
