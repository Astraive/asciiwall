//! Bounded, deterministic temporal glyph hysteresis for caller-owned frame matching.
//!
//! The caller supplies the independent-frame winner and that winner's score alongside the previous
//! glyph's score under the current frame. History contains glyph IDs only; media time and generation
//! come from the caller, never a wall clock. The module does not own native or UI resources.

use core::mem::size_of;

use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, MalformedReason,
    RasterFrameView,
};

use crate::density::{ConversionSettings, convert_structural_temporal};
use crate::font::GlyphTable;
use crate::sampling::{ConversionSource, PatchDescriptors};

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
    /// publication. The retention threshold is
    /// `maximum_threshold * weight * min(elapsed / 1s, 1) * (1 - motion)`. A previous glyph is
    /// kept only with a positive threshold and a strictly smaller score improvement. Zero weight, zero threshold, and full motion use the independent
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
        compatible_elapsed(self.context?, context, options)
    }

    /// Returns the published glyph history when `context` may reuse it: same generation,
    /// geometry, fingerprints, no explicit reset, and a forward media-time step within the gap.
    pub(crate) fn reusable_history(
        &self,
        context: TemporalFrameContext,
        options: TemporalOptions,
    ) -> Option<&[u32]> {
        if context.reset != TemporalReset::None
            || self
                .active_generation
                .is_some_and(|generation| generation != context.generation)
        {
            return None;
        }
        self.compatible_elapsed(context, options)?;
        Some(&self.history)
    }

    pub(crate) const fn active_generation(&self) -> Option<u64> {
        self.active_generation
    }
}

fn compatible_elapsed(
    previous: TemporalFrameContext,
    context: TemporalFrameContext,
    options: TemporalOptions,
) -> Option<u64> {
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

/// Per-cell evidence collected by one temporal structural pass.
#[derive(Debug)]
pub(crate) struct TemporalPass<'a> {
    previous_glyphs: Option<&'a [u32]>,
    previous_features: Option<&'a [[f32; 3]]>,
    motion_scale: f64,
    retained: Vec<Option<AsciiCell>>,
    candidates: Vec<TemporalCandidate>,
    features: Vec<[f32; 3]>,
}

impl<'a> TemporalPass<'a> {
    pub(crate) fn begin(
        &mut self,
        cell_count: usize,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<(), Error> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if self
            .previous_glyphs
            .is_some_and(|glyphs| glyphs.len() != cell_count)
        {
            self.previous_glyphs = None;
        }
        if self
            .previous_features
            .is_some_and(|features| features.len() != cell_count)
        {
            self.previous_features = None;
        }
        let per_cell =
            size_of::<Option<AsciiCell>>() + size_of::<TemporalCandidate>() + size_of::<[f32; 3]>();
        let bytes = cell_count
            .checked_mul(per_cell)
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(Error::SizeOverflow)?;
        if cell_count > MAX_TEMPORAL_CELLS || bytes > budget.max_raster_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }
        self.retained
            .try_reserve_exact(cell_count)
            .map_err(|_| Error::AllocationFailed)?;
        self.candidates
            .try_reserve_exact(cell_count)
            .map_err(|_| Error::AllocationFailed)?;
        self.features
            .try_reserve_exact(cell_count)
            .map_err(|_| Error::AllocationFailed)?;
        Ok(())
    }

    pub(crate) fn previous_glyph(&self, cell_index: usize) -> Option<u32> {
        self.previous_glyphs?.get(cell_index).copied()
    }

    pub(crate) fn record(
        &mut self,
        cell_index: usize,
        winner: AsciiCell,
        best_score: f64,
        retained: Option<(AsciiCell, f64)>,
        descriptor: PatchDescriptors,
    ) -> Result<(), Error> {
        if cell_index != self.candidates.len() || !best_score.is_finite() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let features = [
            descriptor.mean_luminance(),
            descriptor.mean_absolute_dx(),
            descriptor.mean_absolute_dy(),
        ];
        let motion = match self
            .previous_features
            .and_then(|previous| previous.get(cell_index))
        {
            Some(previous) => {
                let change = f64::from((features[0] - previous[0]).abs())
                    + 0.5
                        * (f64::from((features[1] - previous[1]).abs())
                            + f64::from((features[2] - previous[2]).abs()));
                (change / self.motion_scale).clamp(0.0, 1.0)
            }
            // Without comparable history every cell is treated as moving.
            None => 1.0,
        };
        let best_score = best_score.clamp(0.0, 1.0);
        self.candidates.push(TemporalCandidate {
            glyph_id: winner.glyph(),
            best_score,
            previous_score: retained.map_or(best_score, |(_, score)| score.clamp(0.0, 1.0)),
            motion,
        });
        self.retained.push(retained.map(|(cell, _)| cell));
        self.features.push(features);
        Ok(())
    }
}

/// One stabilized frame plus the evidence needed to measure churn, fidelity, and lag.
#[derive(Debug, PartialEq)]
pub struct TemporalStructuralFrame {
    frame: AsciiFrame,
    independent: Vec<u32>,
    changed_cells: usize,
    retained_cells: usize,
}

impl TemporalStructuralFrame {
    /// Returns the published, stabilized frame.
    #[must_use]
    pub const fn frame(&self) -> &AsciiFrame {
        &self.frame
    }

    /// Consumes the result and returns the published frame.
    #[must_use]
    pub fn into_frame(self) -> AsciiFrame {
        self.frame
    }

    /// Returns the independent-frame winner of every cell (what zero temporal weight publishes).
    #[must_use]
    pub fn independent_glyphs(&self) -> &[u32] {
        &self.independent
    }

    /// Returns how many published glyphs differ from the previously published frame; every cell
    /// counts as changed after a reset or without compatible history.
    #[must_use]
    pub const fn changed_cells(&self) -> usize {
        self.changed_cells
    }

    /// Returns how many cells kept their previous glyph instead of the independent winner.
    #[must_use]
    pub const fn retained_cells(&self) -> usize {
        self.retained_cells
    }
}

/// Structural conversion of a frame sequence with bounded, motion-aware glyph hysteresis.
///
/// Each frame is matched independently first; the previous glyph is then re-scored against the
/// current frame and kept only when the independent winner's improvement is below
/// `maximum_threshold * weight * min(elapsed / 1 s, 1) * (1 - motion)`. Local motion per cell is
/// `min(1, (|d mean| + (|d dx| + |d dy|) / 2) / motion_scale)` over the retained patch
/// descriptors of consecutive compatible frames. All history (glyphs and motion features) resets
/// on any [`TemporalReset`], on generation, geometry, source, glyph, or settings changes, and on
/// backward or over-long media-time steps. A generation older than the newest invalidation is
/// rejected with [`Error::Cancelled`] before any work, and failed frames publish nothing.
#[derive(Debug)]
pub struct TemporalStructuralConverter {
    stabilizer: TemporalScratch,
    options: TemporalOptions,
    motion_scale: f64,
    features: Vec<[f32; 3]>,
    features_context: Option<TemporalFrameContext>,
}

impl TemporalStructuralConverter {
    /// Creates a converter. `motion_scale` in `(0, 1]` is the descriptor change treated as full
    /// motion.
    pub fn new(options: TemporalOptions, motion_scale: f64) -> Result<Self, Error> {
        if !motion_scale.is_finite() || motion_scale <= 0.0 || motion_scale > 1.0 {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            stabilizer: TemporalScratch::default(),
            options,
            motion_scale,
            features: Vec::new(),
            features_context: None,
        })
    }

    /// Establishes a newer generation as the only one that may publish; older in-flight frames
    /// fail with [`Error::Cancelled`] and all history is discarded.
    pub fn invalidate(&mut self, generation: u64) {
        if self
            .stabilizer
            .active_generation()
            .is_some_and(|active| generation <= active)
        {
            return;
        }
        self.stabilizer.invalidate(generation);
        self.features = Vec::new();
        self.features_context = None;
    }

    /// Converts one frame of the sequence. `context` must describe this frame's generation,
    /// media time, grid, and source/glyph/settings fingerprints.
    pub fn convert(
        &mut self,
        input: RasterFrameView<'_>,
        glyphs: &GlyphTable,
        settings: &ConversionSettings<'_>,
        context: TemporalFrameContext,
        budget: &Budget,
    ) -> Result<TemporalStructuralFrame, Error> {
        let cancellation = settings.cancellation();
        if self
            .stabilizer
            .active_generation()
            .is_some_and(|generation| generation != context.generation)
        {
            return Err(Error::Cancelled);
        }
        let previous_features = self
            .features_context
            .filter(|_| context.reset == TemporalReset::None)
            .and_then(|previous| compatible_elapsed(previous, context, self.options))
            .map(|_| self.features.as_slice());
        let history = self.stabilizer.reusable_history(context, self.options);
        let mut pass = TemporalPass {
            previous_glyphs: history,
            previous_features,
            motion_scale: self.motion_scale,
            retained: Vec::new(),
            candidates: Vec::new(),
            features: Vec::new(),
        };
        let independent = convert_structural_temporal(
            ConversionSource::View(input),
            glyphs,
            settings,
            &mut pass,
            budget,
        )?;
        let size = independent.size();
        if u64::from(size.columns()) != u64::from(context.grid_width)
            || u64::from(size.rows()) != u64::from(context.grid_height)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let previous_published: Option<Vec<u32>> = match pass.previous_glyphs {
            Some(glyphs) => {
                let mut copy = Vec::new();
                copy.try_reserve_exact(glyphs.len())
                    .map_err(|_| Error::AllocationFailed)?;
                copy.extend_from_slice(glyphs);
                Some(copy)
            }
            None => None,
        };
        let TemporalPass {
            retained,
            candidates,
            features,
            ..
        } = pass;
        let selected =
            self.stabilizer
                .stabilize(context, &candidates, self.options, budget, cancellation)?;
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(selected.len())
            .map_err(|_| Error::AllocationFailed)?;
        let mut independent_glyphs = Vec::new();
        independent_glyphs
            .try_reserve_exact(selected.len())
            .map_err(|_| Error::AllocationFailed)?;
        let (mut changed_cells, mut retained_cells) = (0, 0);
        for (index, &glyph) in selected.iter().enumerate() {
            let winner = independent.cells()[index];
            independent_glyphs.push(winner.glyph());
            let cell = if glyph == winner.glyph() {
                winner
            } else {
                retained_cells += 1;
                retained[index]
                    .filter(|cell| cell.glyph() == glyph)
                    .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?
            };
            changed_cells += usize::from(
                previous_published
                    .as_ref()
                    .is_none_or(|previous| previous[index] != glyph),
            );
            cells.push(cell);
        }
        let glyph_count = u32::try_from(glyphs.glyphs().len()).map_err(|_| Error::SizeOverflow)?;
        let frame = AsciiFrame::try_new(
            size,
            settings.metadata(),
            cells,
            glyph_count,
            budget,
            cancellation,
        )?;
        self.features = features;
        self.features_context = Some(context);
        Ok(TemporalStructuralFrame {
            frame,
            independent: independent_glyphs,
            changed_cells,
            retained_cells,
        })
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
