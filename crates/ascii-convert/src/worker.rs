//! Bounded, generation-aware parallel density conversion.
//!
//! A conversion is split into stable row tiles. Admitted workers (the calling thread plus scoped
//! helper threads) pull tiles from one bounded queue, write disjoint row-major output, patch, and
//! descriptor slices, and reuse one pooled color-sample scratch buffer each. Every cell is computed
//! by the same code as the serial converter, so output is identical for every worker count.
//! Error-diffusion dithering is order dependent and therefore runs serially on one admitted
//! worker instead of entering the tile pool.
//!
//! Cancellation and generation supersession are checked before each tile and every 32 cells, so a
//! superseded job stops within one tile per worker and releases its buffers and reservations.
//! Completion carries its generation; [`GenerationController::publish_if_current`] serializes
//! publication against generation advancement so only current-generation results publish.

use core::mem::size_of;
use core::num::{NonZeroU32, NonZeroUsize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ascii_core::{AsciiCell, Budget, BudgetKind, Error, MalformedReason, RasterFrameView};

use crate::color::{LinearRgb, NormalizedRasterResources};
use crate::density::{
    ConversionSettings, DensityCellContext, DensityConversion, DensityConversionError,
    convert_density_detailed, finish_density_conversion, prepare_density_sampling,
};
use crate::dither::{DitherMode, DitherState};
use crate::font::GlyphTable;
use crate::sampling::{ConversionSource, PatchDescriptors, QualityPatches};

/// Largest accepted tile height in output rows.
pub const MAX_TILE_ROWS: u32 = 64;
/// Largest accepted aggregate worker count for one pool.
pub const MAX_CONVERSION_WORKERS: usize = 64;
const CANCELLATION_CELL_INTERVAL: usize = 32;

/// Shared aggregate admission for concurrently running conversions and their idle scratch.
///
/// Clone the pool and pass it to every preview or job that must share one memory and worker
/// ceiling. A job reserves its output cells, quality patches, tile queue, glyph-table share, and
/// worker scratch before allocating; reservations return on success, failure, or cancellation.
/// Idle scratch kept for reuse stays reserved until [`Self::trim`].
#[derive(Clone, Debug)]
pub struct ConversionWorkerPool {
    shared: Arc<PoolShared>,
}

#[derive(Debug)]
struct PoolShared {
    max_bytes: u64,
    active_bytes: AtomicU64,
    peak_bytes: AtomicU64,
    completed_tiles: AtomicU64,
    max_workers: usize,
    active_workers: AtomicU64,
    idle_scratch: Mutex<Vec<ScratchBuffer>>,
}

#[derive(Debug)]
struct ScratchBuffer {
    samples: Vec<LinearRgb>,
    _reservation: ByteReservation,
}

#[derive(Debug)]
struct ByteReservation {
    shared: Arc<PoolShared>,
    bytes: u64,
}

impl Drop for ByteReservation {
    fn drop(&mut self) {
        self.shared
            .active_bytes
            .fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[derive(Debug)]
struct WorkerReservation {
    shared: Arc<PoolShared>,
    workers: usize,
}

impl Drop for WorkerReservation {
    fn drop(&mut self) {
        self.shared
            .active_workers
            .fetch_sub(self.workers as u64, Ordering::AcqRel);
    }
}

impl ConversionWorkerPool {
    /// Creates a pool with an aggregate byte ceiling and a worker-slot ceiling.
    pub fn new(max_bytes: u64, max_workers: NonZeroUsize) -> Result<Self, Error> {
        if max_workers.get() > MAX_CONVERSION_WORKERS {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            shared: Arc::new(PoolShared {
                max_bytes,
                active_bytes: AtomicU64::new(0),
                peak_bytes: AtomicU64::new(0),
                completed_tiles: AtomicU64::new(0),
                max_workers: max_workers.get(),
                active_workers: AtomicU64::new(0),
                idle_scratch: Mutex::new(Vec::new()),
            }),
        })
    }

    /// Returns the aggregate byte ceiling.
    #[must_use]
    pub fn max_bytes(&self) -> u64 {
        self.shared.max_bytes
    }

    /// Returns the worker-slot ceiling shared by all jobs.
    #[must_use]
    pub fn max_workers(&self) -> usize {
        self.shared.max_workers
    }

    /// Returns bytes reserved by running jobs plus idle reusable scratch.
    #[must_use]
    pub fn active_bytes(&self) -> u64 {
        self.shared.active_bytes.load(Ordering::Acquire)
    }

    /// Returns the highest aggregate reservation observed; never above [`Self::max_bytes`].
    #[must_use]
    pub fn peak_bytes(&self) -> u64 {
        self.shared.peak_bytes.load(Ordering::Acquire)
    }

    /// Returns how many row tiles all jobs on this pool have completed (a progress diagnostic).
    #[must_use]
    pub fn completed_tiles(&self) -> u64 {
        self.shared.completed_tiles.load(Ordering::Acquire)
    }

    /// Returns worker slots held by running jobs.
    #[must_use]
    pub fn active_workers(&self) -> usize {
        self.shared.active_workers.load(Ordering::Acquire) as usize
    }

    /// Returns bytes held by idle scratch buffers kept for reuse.
    #[must_use]
    pub fn idle_scratch_bytes(&self) -> u64 {
        self.idle()
            .iter()
            .map(|buffer| buffer._reservation.bytes)
            .sum()
    }

    /// Releases idle scratch buffers and their reservations.
    pub fn trim(&self) {
        let released = core::mem::take(&mut *self.idle());
        drop(released);
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<ScratchBuffer>> {
        self.shared
            .idle_scratch
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn reserve_bytes(&self, bytes: u64) -> Result<ByteReservation, Error> {
        let mut active = self.shared.active_bytes.load(Ordering::Acquire);
        loop {
            let next = active
                .checked_add(bytes)
                .filter(|next| *next <= self.shared.max_bytes)
                .ok_or(Error::BudgetExceeded(BudgetKind::RasterBytes))?;
            match self.shared.active_bytes.compare_exchange_weak(
                active,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.shared.peak_bytes.fetch_max(next, Ordering::AcqRel);
                    return Ok(ByteReservation {
                        shared: Arc::clone(&self.shared),
                        bytes,
                    });
                }
                Err(observed) => active = observed,
            }
        }
    }

    fn reserve_workers(&self, requested: usize) -> Result<WorkerReservation, Error> {
        let mut active = self.shared.active_workers.load(Ordering::Acquire);
        loop {
            let available = self.shared.max_workers.saturating_sub(active as usize);
            if available == 0 {
                return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
            }
            let workers = requested.min(available).max(1);
            match self.shared.active_workers.compare_exchange_weak(
                active,
                active + workers as u64,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(WorkerReservation {
                        shared: Arc::clone(&self.shared),
                        workers,
                    });
                }
                Err(observed) => active = observed,
            }
        }
    }

    /// Takes reusable scratch with at least `samples` capacity or reserves and allocates new.
    fn acquire_scratch(&self, samples: usize) -> Result<ScratchBuffer, Error> {
        if let Some(buffer) = {
            let mut idle = self.idle();
            let position = idle
                .iter()
                .position(|buffer| buffer.samples.capacity() >= samples);
            position.map(|position| idle.swap_remove(position))
        } {
            return Ok(buffer);
        }
        let bytes = u64::try_from(samples)
            .ok()
            .and_then(|samples| samples.checked_mul(size_of::<LinearRgb>() as u64))
            .ok_or(Error::SizeOverflow)?;
        let reservation = self.reserve_bytes(bytes)?;
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(samples)
            .map_err(|_| Error::AllocationFailed)?;
        Ok(ScratchBuffer {
            samples: buffer,
            _reservation: reservation,
        })
    }

    fn release_scratch(&self, mut buffers: Vec<ScratchBuffer>) {
        let mut idle = self.idle();
        for mut buffer in buffers.drain(..) {
            buffer.samples.clear();
            if idle.len() < self.shared.max_workers {
                idle.push(buffer);
            }
        }
    }
}

/// Monotonic generation owner; a newer generation supersedes older queued or running jobs.
#[derive(Debug)]
pub struct GenerationController {
    current: Mutex<u64>,
    published: AtomicU64,
}

impl GenerationController {
    /// Creates a controller whose current generation is `initial`.
    #[must_use]
    pub fn new(initial: u64) -> Self {
        Self {
            current: Mutex::new(initial),
            published: AtomicU64::new(0),
        }
    }

    /// Returns the current generation.
    #[must_use]
    pub fn current(&self) -> u64 {
        *self.lock()
    }

    /// Advances to a new generation, superseding all older work. Never wraps.
    pub fn advance(&self) -> Result<u64, Error> {
        let mut current = self.lock();
        *current = current.checked_add(1).ok_or(Error::SizeOverflow)?;
        Ok(*current)
    }

    /// Returns whether `generation` is still current.
    #[must_use]
    pub fn is_current(&self, generation: u64) -> bool {
        *self.lock() == generation
    }

    /// Runs `publish` only while `generation` is current, serialized against [`Self::advance`].
    pub fn publish_if_current(&self, generation: u64, publish: impl FnOnce()) -> bool {
        let current = self.lock();
        if *current != generation {
            return false;
        }
        publish();
        self.published.fetch_add(1, Ordering::AcqRel);
        drop(current);
        true
    }

    /// Returns how many publications succeeded.
    #[must_use]
    pub fn publications(&self) -> u64 {
        self.published.load(Ordering::Acquire)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, u64> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Requested parallelism for one job.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkerOptions {
    workers: NonZeroUsize,
    tile_rows: NonZeroU32,
}

impl WorkerOptions {
    /// Requests up to `workers` threads (including the caller) over tiles of `tile_rows` rows.
    pub fn new(workers: NonZeroUsize, tile_rows: NonZeroU32) -> Result<Self, Error> {
        if workers.get() > MAX_CONVERSION_WORKERS || tile_rows.get() > MAX_TILE_ROWS {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self { workers, tile_rows })
    }

    /// Returns the requested worker count.
    #[must_use]
    pub const fn workers(self) -> NonZeroUsize {
        self.workers
    }

    /// Returns the tile height in rows.
    #[must_use]
    pub const fn tile_rows(self) -> NonZeroU32 {
        self.tile_rows
    }
}

/// A completed job and the generation it belongs to.
#[derive(Debug)]
pub struct WorkerConversion {
    conversion: DensityConversion,
    generation: u64,
    workers: usize,
    tiles: usize,
    reserved_bytes: u64,
}

impl WorkerConversion {
    /// Returns the completed conversion.
    #[must_use]
    pub const fn conversion(&self) -> &DensityConversion {
        &self.conversion
    }

    /// Consumes the result and returns the conversion.
    #[must_use]
    pub fn into_conversion(self) -> DensityConversion {
        self.conversion
    }

    /// Returns the generation this job ran for.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the admitted worker count (1 for serial error diffusion).
    #[must_use]
    pub const fn workers(&self) -> usize {
        self.workers
    }

    /// Returns the number of row tiles scheduled (1 for serial error diffusion).
    #[must_use]
    pub const fn tiles(&self) -> usize {
        self.tiles
    }

    /// Returns the aggregate bytes this job reserved while it ran (excluding reused scratch).
    #[must_use]
    pub const fn reserved_bytes(&self) -> u64 {
        self.reserved_bytes
    }

    /// Publishes through `controller` only if this result's generation is still current.
    pub fn publish_if_current(
        self,
        controller: &GenerationController,
        publish: impl FnOnce(DensityConversion),
    ) -> bool {
        let generation = self.generation;
        let mut value = Some(self.conversion);
        controller.publish_if_current(generation, || {
            if let Some(conversion) = value.take() {
                publish(conversion);
            }
        })
    }
}

struct Tile<'a> {
    first_row: u32,
    cells: &'a mut [AsciiCell],
    luminance: &'a mut [f32],
    descriptors: &'a mut [PatchDescriptors],
}

/// Converts `input` like [`convert_density_detailed`], splitting independent cells across a
/// bounded worker pool. The result is identical for every worker count and tile height.
///
/// Fails with [`Error::Cancelled`] when `generation` is not current at admission, at any tile or
/// 32-cell boundary, or at completion; superseded jobs publish nothing. Admission fails with
/// [`Error::BudgetExceeded`] when the pool cannot reserve the job's bytes
/// ([`BudgetKind::RasterBytes`]) or any worker slot ([`BudgetKind::WorkUnits`]). Error-diffusion
/// dithering and adjusted conversions run serially on one admitted worker.
///
/// Cancellation observed in any stage (normalization, sampling, color fit, or a tile boundary) is
/// reported uniformly as `DensityConversionError::Core(Error::Cancelled)`.
#[allow(clippy::too_many_arguments)]
pub fn convert_density_workers(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    budget: &Budget,
    resources: &NormalizedRasterResources,
    pool: &ConversionWorkerPool,
    generations: &GenerationController,
    generation: u64,
    options: WorkerOptions,
) -> Result<WorkerConversion, DensityConversionError> {
    convert_workers_impl(
        input,
        glyphs,
        settings,
        budget,
        resources,
        pool,
        generations,
        generation,
        options,
    )
    .map_err(uniform_cancellation)
}

fn uniform_cancellation(error: DensityConversionError) -> DensityConversionError {
    use crate::color::ColorNormalizationError;
    use crate::color_fit::ColorFitError;
    use crate::palette::PaletteError;
    match error {
        DensityConversionError::ColorNormalization(ColorNormalizationError::Raster(
            Error::Cancelled,
        ))
        | DensityConversionError::ColorFit(ColorFitError::Core(Error::Cancelled))
        | DensityConversionError::ColorFit(ColorFitError::Palette(PaletteError::Core(
            Error::Cancelled,
        ))) => DensityConversionError::Core(Error::Cancelled),
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
fn convert_workers_impl(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    budget: &Budget,
    resources: &NormalizedRasterResources,
    pool: &ConversionWorkerPool,
    generations: &GenerationController,
    generation: u64,
    options: WorkerOptions,
) -> Result<WorkerConversion, DensityConversionError> {
    let settings = *settings;
    let cancellation = settings.cancellation();
    let superseded = || !generations.is_current(generation) || cancellation.is_cancelled();
    if superseded() {
        return Err(Error::Cancelled.into());
    }
    let source = ConversionSource::View(input);
    let (sampling, grid_budget, glyph_count, color_samples_per_cell) =
        prepare_density_sampling(&source, glyphs, settings, budget)?;
    let size = sampling.preflight().grid_size();
    let columns = size.columns() as usize;
    let rows = size.rows();
    let cell_count = grid_budget.cell_count_usize();
    let tile_rows = options.tile_rows.get();
    let tile_count = rows.div_ceil(tile_rows) as usize;

    let glyph_bytes = glyph_table_bytes(glyphs)?;
    let output_bytes = bytes_of::<AsciiCell>(cell_count)?;
    let patch_bytes = match sampling.patch() {
        Some(dimensions) => QualityPatches::planned_bytes(dimensions, cell_count)?,
        None => 0,
    };
    let serial = settings.adjustments().is_some()
        || matches!(settings.dither(), DitherMode::ErrorDiffusion { .. });
    let queue_bytes = if serial {
        0
    } else {
        bytes_of::<Tile<'_>>(tile_count)?
    };
    let job_bytes = [output_bytes, patch_bytes, queue_bytes, glyph_bytes]
        .into_iter()
        .try_fold(0_u64, u64::checked_add)
        .ok_or(Error::SizeOverflow)?;
    let job_reservation = pool.reserve_bytes(job_bytes)?;
    let requested = if serial {
        1
    } else {
        options.workers.get().min(tile_count.max(1))
    };
    let workers = pool.reserve_workers(requested)?;

    if serial {
        let conversion = convert_density_detailed(input, glyphs, &settings, budget, resources)?;
        if superseded() {
            return Err(Error::Cancelled.into());
        }
        drop(workers);
        drop(job_reservation);
        return Ok(WorkerConversion {
            conversion,
            generation,
            workers: 1,
            tiles: 1,
            reserved_bytes: job_bytes,
        });
    }

    let color_samples = usize::try_from(color_samples_per_cell).map_err(|_| Error::SizeOverflow)?;
    let mut scratch = Vec::new();
    scratch
        .try_reserve_exact(workers.workers)
        .map_err(|_| Error::AllocationFailed)?;
    let mut scratch_bytes = 0_u64;
    if settings.color_fit().is_some() {
        for _ in 0..workers.workers {
            let buffer = pool.acquire_scratch(color_samples)?;
            scratch_bytes += buffer._reservation.bytes;
            scratch.push(buffer);
        }
    }

    let normalized = source.normalize(budget, cancellation, resources)?;
    let normalization_warning = normalized.warning();
    let mut patches = sampling.allocate_patches(cell_count, cancellation)?;
    let mut cells = Vec::new();
    cells
        .try_reserve_exact(cell_count)
        .map_err(|_| Error::AllocationFailed)?;
    cells.resize(cell_count, AsciiCell::new(0, [0; 4], [0; 4]));

    let context = DensityCellContext::new(sampling, &normalized, glyphs, settings, budget);
    let abort = AtomicBool::new(false);
    let failure: Mutex<Option<(usize, DensityConversionError)>> = Mutex::new(None);
    {
        let tile_cells = columns * tile_rows as usize;
        let (patch_len, luminance, descriptors): (usize, &mut [f32], &mut [PatchDescriptors]) =
            match patches.as_mut() {
                Some(patches) => patches.tile_storage_mut(cell_count)?,
                None => (0, &mut [], &mut []),
            };
        let mut tiles = Vec::new();
        tiles
            .try_reserve_exact(tile_count)
            .map_err(|_| Error::AllocationFailed)?;
        let mut luminance_chunks = luminance.chunks_mut((tile_cells * patch_len).max(1));
        let mut descriptor_chunks = descriptors.chunks_mut(tile_cells.max(1));
        for (index, cells) in cells.chunks_mut(tile_cells.max(1)).enumerate() {
            tiles.push(Tile {
                first_row: u32::try_from(index).map_err(|_| Error::SizeOverflow)? * tile_rows,
                cells,
                luminance: luminance_chunks.next().unwrap_or_default(),
                descriptors: descriptor_chunks.next().unwrap_or_default(),
            });
        }
        let queue = Mutex::new(tiles.into_iter().enumerate());
        let run_worker = |scratch: Option<&mut ScratchBuffer>| {
            let mut scratch = scratch.map(|buffer| &mut buffer.samples);
            let mut dither = match DitherState::new(
                settings.dither(),
                columns,
                rows as usize,
                budget,
                cancellation,
            ) {
                Ok(dither) => dither,
                Err(error) => {
                    record_failure(&failure, &abort, 0, error.into());
                    return;
                }
            };
            loop {
                if abort.load(Ordering::Acquire) {
                    return;
                }
                if superseded() {
                    record_failure(&failure, &abort, 0, Error::Cancelled.into());
                    return;
                }
                let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                let Some((tile_index, tile)) = next else {
                    return;
                };
                if let Err(error) = run_tile(
                    &context,
                    tile,
                    columns,
                    patch_len,
                    scratch.as_deref_mut(),
                    &mut dither,
                    &superseded,
                    &abort,
                ) {
                    record_failure(&failure, &abort, tile_index, error);
                    return;
                }
                pool.shared.completed_tiles.fetch_add(1, Ordering::AcqRel);
            }
        };
        let mut scratch_iter = scratch.iter_mut();
        let first = scratch_iter.next();
        std::thread::scope(|scope| {
            for _ in 1..workers.workers {
                let buffer = scratch_iter.next();
                scope.spawn(|| run_worker(buffer));
            }
            run_worker(first);
        });
    }
    pool.release_scratch(scratch);
    if let Some((_, error)) = failure.into_inner().unwrap_or_else(PoisonError::into_inner) {
        return Err(error);
    }
    if superseded() {
        return Err(Error::Cancelled.into());
    }
    drop(normalized);
    let conversion = finish_density_conversion(
        cells,
        patches,
        sampling,
        glyphs,
        settings,
        glyph_count,
        normalization_warning,
        budget,
    )?;
    let admitted = workers.workers;
    drop(workers);
    drop(job_reservation);
    Ok(WorkerConversion {
        conversion,
        generation,
        workers: admitted,
        tiles: tile_count,
        reserved_bytes: job_bytes + scratch_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_tile(
    context: &DensityCellContext<'_>,
    tile: Tile<'_>,
    columns: usize,
    patch_len: usize,
    mut scratch: Option<&mut Vec<LinearRgb>>,
    dither: &mut DitherState,
    superseded: &impl Fn() -> bool,
    abort: &AtomicBool,
) -> Result<(), DensityConversionError> {
    let mut luminance = tile.luminance.chunks_mut(patch_len.max(1));
    for (offset, cell) in tile.cells.iter_mut().enumerate() {
        if offset.is_multiple_of(CANCELLATION_CELL_INTERVAL) && offset > 0 {
            if abort.load(Ordering::Acquire) {
                return Err(Error::Cancelled.into());
            }
            if superseded() {
                return Err(Error::Cancelled.into());
            }
        }
        let row =
            tile.first_row + u32::try_from(offset / columns).map_err(|_| Error::SizeOverflow)?;
        let column = u32::try_from(offset % columns).map_err(|_| Error::SizeOverflow)?;
        let patch_output = if patch_len == 0 {
            None
        } else {
            Some(
                luminance
                    .next()
                    .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?,
            )
        };
        let (value, descriptor) = context.cell(
            row,
            column,
            patch_output,
            scratch.as_deref_mut(),
            dither,
            #[cfg(test)]
            None,
        )?;
        *cell = value;
        if let (Some(slot), Some(descriptor)) = (tile.descriptors.get_mut(offset), descriptor) {
            *slot = descriptor;
        }
    }
    Ok(())
}

fn record_failure(
    failure: &Mutex<Option<(usize, DensityConversionError)>>,
    abort: &AtomicBool,
    tile: usize,
    error: DensityConversionError,
) {
    abort.store(true, Ordering::Release);
    let mut slot = failure.lock().unwrap_or_else(PoisonError::into_inner);
    // Prefer a real failure over cancellation, then the earliest tile, for stable reporting.
    let replace = match slot.as_ref() {
        None => true,
        Some((existing_tile, existing)) => {
            let existing_cancel =
                matches!(existing, DensityConversionError::Core(Error::Cancelled));
            let new_cancel = matches!(error, DensityConversionError::Core(Error::Cancelled));
            (existing_cancel && !new_cancel)
                || (existing_cancel == new_cancel && tile < *existing_tile)
        }
    };
    if replace {
        *slot = Some((tile, error));
    }
}

fn bytes_of<T>(count: usize) -> Result<u64, Error> {
    u64::try_from(count)
        .ok()
        .and_then(|count| count.checked_mul(size_of::<T>() as u64))
        .ok_or(Error::SizeOverflow)
}

/// Resident bytes of the immutable glyph table shared (borrowed, never copied) by all workers.
fn glyph_table_bytes(glyphs: &GlyphTable) -> Result<u64, Error> {
    glyphs.glyphs().iter().try_fold(0_u64, |total, glyph| {
        total
            .checked_add(glyph.mask().len() as u64)
            .and_then(|total| total.checked_add(size_of_val(glyph) as u64))
            .ok_or(Error::SizeOverflow)
    })
}
