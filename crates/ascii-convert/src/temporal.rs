//! Bounded, deterministic temporal glyph hysteresis for caller-owned frame matching.
//!
//! The caller supplies the independent-frame winner and that winner's score alongside the previous
//! glyph's score under the current frame. History contains glyph IDs only; media time and generation
//! come from the caller, never a wall clock. The module does not own native or UI resources.

use core::mem::size_of;

use ascii_core::{Budget, BudgetKind, CancellationToken, Error, MalformedReason};

/// Hard cap on retained or processed temporal cell state for one grid.
pub const MAX_TEMPORAL_CELLS: usize = 1_000_000;
/// Upper bound on candidate processing operations per frame.
pub const MAX_TEMPORAL_WORK_UNITS: u64 = 1_000_000;
/// Time scale over which hysteresis reaches its configured maximum threshold (one second).
pub const TEMPORAL_HYSTERESIS_RAMP_NS: u64 = 1_000_000_000;
const CANCELLATION_TILE: usize = 256;
/// Largest configured age for reusable temporal glyph history (30 seconds).
pub const MAX_TEMPORAL_HISTORY_GAP_NS: u64 = 30_000_000_000;

/// A caller-provided reason to discard all retained glyph history before this frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TemporalReset {
    /// No explicit reset; compatibility and media-time checks still apply.
    None,
    /// The frame starts a new scene.
    HardCut,
    /// Playback sought to another position.
    Seek,
    /// The decoded source changed.
    SourceChange,
    /// Font metrics, glyph table, or grid geometry changed.
    FontOrGridChange,
    /// Decoding reported a missing or discontinuous frame.
    DecodeDiscontinuity,
}

/// Semantic context required to safely reuse history across adjacent frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TemporalFrameContext {
    generation: u64,
    media_time_ns: u64,
    grid_width: u32,
    grid_height: u32,
    source_fingerprint: [u8; 32],
    glyph_fingerprint: [u8; 32],
    settings_fingerprint: [u8; 32],
    reset: TemporalReset,
}

impl TemporalFrameContext {
    /// Creates a context from normalized caller media time and semantic configuration identities.
    #[must_use]
    pub const fn new(
        generation: u64,
        media_time_ns: u64,
        grid_width: u32,
        grid_height: u32,
        source_fingerprint: [u8; 32],
        glyph_fingerprint: [u8; 32],
        settings_fingerprint: [u8; 32],
    ) -> Self {
        Self {
            generation,
            media_time_ns,
            grid_width,
            grid_height,
            source_fingerprint,
            glyph_fingerprint,
            settings_fingerprint,
            reset: TemporalReset::None,
        }
    }

    /// Marks a discontinuity that must clear all temporal state before processing this frame.
    #[must_use]
    pub const fn with_reset(mut self, reset: TemporalReset) -> Self {
        self.reset = reset;
        self
    }
}

/// Controls temporal retention. Thresholds are normalized score deltas in `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TemporalOptions {
    weight: f64,
    maximum_threshold: f64,
    maximum_history_gap_ns: u64,
}

impl TemporalOptions {
    /// Creates validated controls. A zero weight disables retention exactly.
    pub fn new(
        weight: f64,
        maximum_threshold: f64,
        maximum_history_gap_ns: u64,
    ) -> Result<Self, Error> {
        if !weight.is_finite()
            || !(0.0..=1.0).contains(&weight)
            || !maximum_threshold.is_finite()
            || !(0.0..=1.0).contains(&maximum_threshold)
            || maximum_history_gap_ns == 0
            || maximum_history_gap_ns > MAX_TEMPORAL_HISTORY_GAP_NS
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            weight,
            maximum_threshold,
            maximum_history_gap_ns,
        })
    }
}

/// One independent-frame winner and its score against the current frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TemporalCandidate {
    /// Glyph selected by the independent-frame matcher.
    pub glyph_id: u32,
    /// Current-frame score of the independent winner; lower is better.
    pub best_score: f64,
    /// Current-frame score of the retained previous glyph; lower is better.
    pub previous_score: f64,
    /// Local motion in `[0, 1]`; use `1.0` to disable retention when no estimate is available.
    pub motion: f64,
}

/// Reusable, bounded storage for prior glyph IDs and one completed output grid.
#[derive(Debug, Default)]
pub struct TemporalScratch {
    history: Vec<u32>,
    output: Vec<u32>,
    active_generation: Option<u64>,
    context: Option<TemporalFrameContext>,
}

impl TemporalScratch {
    /// Invalidates history and establishes a newer generation as the only one accepted.
    ///
    /// Repeated or older invalidations are ignored; use [`Self::reset`] to clear history within
    /// the current generation. This synchronous check does not prevent stale completed work from
    /// publishing at the application layer.
    pub fn invalidate(&mut self, generation: u64) {
        if self
            .active_generation
            .is_some_and(|active| generation <= active)
        {
            return;
        }
        self.reset();
        self.active_generation = Some(generation);
    }

    /// Drops prior glyphs and scratch allocations without changing the generation barrier.
    pub fn reset(&mut self) {
        self.history = Vec::new();
        self.output = Vec::new();
        self.context = None;
    }

    /// Returns stabilized glyph IDs, or an error without publishing a partial frame.
    ///
    /// Compatible history is preserved on failure. An explicit reset from the active generation
    /// discards history even if its frame fails. With valid grid dimensions, repeated/backward
    /// timestamps, excessive gaps, or changed frame identities also discard history before checking
    /// cancellation, payload, or budgets. The next successful frame reseeds history.
    ///
    /// The raster budget must cover two `u32` glyph IDs per cell, and both buffer capacities
    /// together must fit that budget. Work is bounded per cell and polls every 256 cells and before
    /// publication. The retention threshold is `maximum_threshold * weight * min(elapsed / 1s, 1)
    /// * (1 - motion)`. A previous glyph is kept only with a positive threshold and a strictly
    /// smaller score improvement. Zero weight, zero threshold, and full motion use the independent
    /// winner even on a score tie.
    pub fn stabilize<'a>(
        &'a mut self,
        context: TemporalFrameContext,
        candidates: &[TemporalCandidate],
        options: TemporalOptions,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<&'a [u32], Error> {
        self.stabilize_with_poll(context, candidates, options, budget, || {
            cancellation.is_cancelled()
        })
    }

    fn stabilize_with_poll<'a>(
        &'a mut self,
        context: TemporalFrameContext,
        candidates: &[TemporalCandidate],
        options: TemporalOptions,
        budget: &Budget,
        mut is_cancelled: impl FnMut() -> bool,
    ) -> Result<&'a [u32], Error> {
        if self
            .active_generation
            .is_some_and(|generation| generation != context.generation)
        {
            return Err(Error::Cancelled);
        }
        if context.reset != TemporalReset::None {
            self.context = None;
            self.history.clear();
        }
        let count = usize::try_from(context.grid_width)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(usize::try_from(context.grid_height).map_err(|_| Error::SizeOverflow)?)
            .ok_or(Error::SizeOverflow)?;
        if count == 0 || count > MAX_TEMPORAL_CELLS {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        // A discontinuity in valid context metadata survives an unusable frame payload.
        let elapsed_ns = self.compatible_elapsed(context, options);
        if elapsed_ns.is_none() && self.context.take().is_some() {
            self.history.clear();
        }
        if is_cancelled() {
            return Err(Error::Cancelled);
        }
        if count != candidates.len() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let work = u64::try_from(count).map_err(|_| Error::SizeOverflow)?;
        if work > MAX_TEMPORAL_WORK_UNITS || work > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let total_bytes = raster_bytes(count.checked_mul(2).ok_or(Error::SizeOverflow)?)?;
        if total_bytes > budget.max_raster_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }

        let stability = elapsed_ns.map_or(0.0, |elapsed| {
            options.maximum_threshold
                * options.weight
                * (elapsed.min(TEMPORAL_HYSTERESIS_RAMP_NS) as f64
                    / TEMPORAL_HYSTERESIS_RAMP_NS as f64)
        });
        if elapsed_ns.is_none() {
            if self.history.capacity() != count {
                self.history = Vec::new();
            }
            if self.output.capacity() != count && self.history.capacity() == count {
                core::mem::swap(&mut self.history, &mut self.output);
            }
        }
        let reuse_output = self.output.capacity() == count;
        let planned_cells = self
            .history
            .capacity()
            .checked_add(count)
            .ok_or(Error::SizeOverflow)?;
        if raster_bytes(planned_cells)? > budget.max_raster_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }
        // A newly allocated staging buffer stays local until the frame succeeds.
        let mut staging = Vec::new();
        let output = if reuse_output {
            &mut self.output
        } else {
            self.output = Vec::new();
            staging
                .try_reserve_exact(count)
                .map_err(|_| Error::AllocationFailed)?;
            if staging.capacity() > MAX_TEMPORAL_CELLS
                || raster_bytes(
                    self.history
                        .capacity()
                        .checked_add(staging.capacity())
                        .ok_or(Error::SizeOverflow)?,
                )? > budget.max_raster_bytes()
            {
                return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
            }
            &mut staging
        };
        for (index, candidate) in candidates.iter().enumerate() {
            if index % CANCELLATION_TILE == 0 && is_cancelled() {
                output.clear();
                return Err(Error::Cancelled);
            }
            if !valid_unit_value(candidate.best_score)
                || !valid_unit_value(candidate.previous_score)
                || !valid_unit_value(candidate.motion)
            {
                output.clear();
                return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
            }
            let threshold = stability * (1.0 - candidate.motion);
            let improvement = candidate.previous_score - candidate.best_score;
            let selected = if threshold > 0.0 && improvement < threshold {
                self.history[index]
            } else {
                candidate.glyph_id
            };
            output.push(selected);
        }
        if is_cancelled() {
            output.clear();
            return Err(Error::Cancelled);
        }
        core::mem::swap(&mut self.history, output);
        output.clear();
        if !reuse_output {
            self.output = staging;
        }
        self.context = Some(context);
        self.active_generation.get_or_insert(context.generation);
        Ok(&self.history)
    }

    fn compatible_elapsed(
        &self,
        context: TemporalFrameContext,
        options: TemporalOptions,
    ) -> Option<u64> {
        let previous = self.context?;
        let elapsed = context.media_time_ns.checked_sub(previous.media_time_ns)?;
        (previous.generation == context.generation
            && previous.grid_width == context.grid_width
            && previous.grid_height == context.grid_height
            && previous.source_fingerprint == context.source_fingerprint
            && previous.glyph_fingerprint == context.glyph_fingerprint
            && previous.settings_fingerprint == context.settings_fingerprint
            && elapsed > 0
            && elapsed <= options.maximum_history_gap_ns)
            .then_some(elapsed)
    }
}

fn valid_unit_value(value: f64) -> bool {
    (0.0..=1.0).contains(&value)
}

fn raster_bytes(cells: usize) -> Result<u64, Error> {
    let bytes = cells
        .checked_mul(size_of::<u32>())
        .ok_or(Error::SizeOverflow)?;
    let _allocation_layout = isize::try_from(bytes).map_err(|_| Error::SizeOverflow)?;
    u64::try_from(bytes).map_err(|_| Error::SizeOverflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_staging_preserves_history_and_releases_its_allocation() {
        const CELLS: usize = CANCELLATION_TILE + 1;
        let frame = |time| {
            TemporalFrameContext::new(
                1,
                time,
                u32::try_from(CELLS).expect("fixture width fits u32"),
                1,
                [1; 32],
                [2; 32],
                [3; 32],
            )
        };
        let initial = TemporalCandidate {
            glyph_id: 1,
            best_score: 0.0,
            previous_score: 0.0,
            motion: 0.0,
        };
        let next = TemporalCandidate {
            glyph_id: 2,
            motion: 1.0,
            ..initial
        };
        let options = TemporalOptions::new(1.0, 0.25, 1_000).expect("valid test options");
        let budget = Budget::new(1, 8_192, 1_000);
        let token = CancellationToken::new();
        // Poll 3 is after the first tile; poll 4 is just before publication.
        for cancel_at in [3, 4] {
            let mut state = TemporalScratch::default();
            state
                .stabilize(frame(0), &[initial; CELLS], options, &budget, &token)
                .expect("initial frame fits budget");
            let baseline = state.history.capacity() + state.output.capacity();
            let mut polls = 0;
            assert_eq!(
                state.stabilize_with_poll(frame(1), &[next; CELLS], options, &budget, || {
                    polls += 1;
                    polls == cancel_at
                }),
                Err(Error::Cancelled)
            );
            assert_eq!(state.history.capacity() + state.output.capacity(), baseline);
            let retain = TemporalCandidate {
                motion: 0.0,
                ..next
            };
            assert_eq!(
                state
                    .stabilize(frame(1), &[retain; CELLS], options, &budget, &token)
                    .expect("later work still reads the committed history"),
                [1; CELLS]
            );
        }
    }
}
