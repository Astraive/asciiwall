//! Bounded patch descriptors and a deterministic glyph shortlist for structural matching.
//!
//! Coverage is normalized to ink coverage in `[0, 1]` relative to the configured foreground and
//! background luminances. Patch values are integrated onto measured glyph-cell pixels by exact
//! sample/cell overlap before applying the same zero-padded central differences as glyph masks.
//! This uses only available patch values and does not recover detail omitted by nearest sampling.
//! Mean gradient and orientation energy therefore use the same cell geometry and normalization as
//! immutable glyph masks. The shortlist score is a normalized weighted distance in `[0, 1]`; it is
//! an inexpensive descriptor distance, not a reconstruction score.

use std::collections::BinaryHeap;
use std::mem::size_of;
use std::vec::Vec;

use ascii_core::{Budget, BudgetKind, CancellationToken, Error, MalformedReason};
use sha2::{Digest, Sha256};

use crate::font::GlyphTable;
use crate::glyphs::EdgeOrientation as GlyphEdgeOrientation;
use crate::sampling::PatchDimensions;

const DESCRIPTOR_VERSION: u32 = 2;
const CANCELLATION_INTERVAL: usize = 256;
const SHORTLIST_CANCELLATION_INTERVAL: usize = 64;
const MAX_CELL_COVERAGE_QUERIES: u64 = 5; // Center plus four neighboring coverage samples.
const FIXED_CELL_DESCRIPTOR_WORK: u64 = 8; // Cell bookkeeping and finite-difference binning.
const MASK_PIXEL_DESCRIPTOR_WORK: u64 = 5; // One mask-hash byte plus up to four gradient neighbors.
const GLYPH_RECORD_DESCRIPTOR_WORK: u64 = 2; // Validation and descriptor record processing.

/// Maximum supported glyph repertoire and candidate limit.
///
/// Glyph tables currently contain at most 4096 measured masks. A shortlist is additionally
/// required not to exceed the particular table's glyph count.
pub const MAX_STRUCTURAL_CANDIDATES: usize = 4096;

/// Four normalized gradient-energy bins in the same order and classification as glyph masks.
///
/// The components are horizontal, vertical, positive diagonal, and negative diagonal. They are
/// all zero when sampled coverage has no gradient; otherwise they sum to one within floating
/// point rounding.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StructuralOrientation {
    horizontal: f32,
    vertical: f32,
    diagonal_positive: f32,
    diagonal_negative: f32,
}

impl StructuralOrientation {
    /// Returns energy assigned to horizontal edges.
    #[must_use]
    pub const fn horizontal(self) -> f32 {
        self.horizontal
    }

    /// Returns energy assigned to vertical edges.
    #[must_use]
    pub const fn vertical(self) -> f32 {
        self.vertical
    }

    /// Returns energy assigned to positive-diagonal edges.
    #[must_use]
    pub const fn diagonal_positive(self) -> f32 {
        self.diagonal_positive
    }

    /// Returns energy assigned to negative-diagonal edges.
    #[must_use]
    pub const fn diagonal_negative(self) -> f32 {
        self.diagonal_negative
    }
}

/// Normalized patch or glyph-mask coverage and edge measurements.
///
/// Mean coverage, mean gradient, and each orientation component are in `[0, 1]`. A
/// zero-coverage patch has zero mean gradient and four zero orientation components; nonzero
/// constant coverage retains the same zero-extended cell-boundary gradients as glyph masks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StructuralDescriptor {
    dimensions: PatchDimensions,
    cell_width: u32,
    cell_height: u32,
    mean_coverage: f32,
    mean_gradient: f32,
    edge_orientation: StructuralOrientation,
}

impl StructuralDescriptor {
    /// Describes one row-major linear-luminance patch in the measured glyph-cell geometry.
    ///
    /// Luminance samples and foreground/background luminances must be finite values in `[0, 1]`;
    /// foreground and background must differ. Samples are converted to normalized ink coverage
    /// using `(luminance - background) / (foreground - background)`, preserving the same mask
    /// polarity for light-on-dark and dark-on-light conversion. Available patch coverage is
    /// integrated onto the measured glyph-cell pixel grid by exact subcell overlap, then measured
    /// with the glyph-mask zero-padded central-difference rules. This does not recover detail
    /// omitted by nearest sampling. The bounded patch and worst-case cell-grid work are checked
    /// against `budget`; no scratch allocation is made, and cancellation is polled at bounded
    /// patch, overlap, and cell intervals.
    pub fn from_luminance(
        luminance: &[f32],
        dimensions: PatchDimensions,
        cell_dimensions: (u32, u32),
        foreground_luminance: f32,
        background_luminance: f32,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<Self, Error> {
        let (cell_width, cell_height) = cell_dimensions;
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if cell_width == 0
            || cell_height == 0
            || !foreground_luminance.is_finite()
            || !background_luminance.is_finite()
            || !(0.0..=1.0).contains(&foreground_luminance)
            || !(0.0..=1.0).contains(&background_luminance)
            || foreground_luminance == background_luminance
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }

        let width = usize::try_from(dimensions.width()).map_err(|_| Error::SizeOverflow)?;
        let height = usize::try_from(dimensions.height()).map_err(|_| Error::SizeOverflow)?;
        let sample_count = width.checked_mul(height).ok_or(Error::SizeOverflow)?;
        if sample_count == 0 || luminance.len() != sample_count {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }

        let patch_width = u64::from(dimensions.width());
        let patch_height = u64::from(dimensions.height());
        let cell_width_u64 = u64::from(cell_width);
        let cell_height_u64 = u64::from(cell_height);
        let cell_count_u64 = cell_width_u64
            .checked_mul(cell_height_u64)
            .ok_or(Error::SizeOverflow)?;
        let cell_count = usize::try_from(cell_count_u64).map_err(|_| Error::SizeOverflow)?;
        let maximum_overlaps = max_resample_overlaps(patch_width, cell_width_u64)?
            .checked_mul(max_resample_overlaps(patch_height, cell_height_u64)?)
            .ok_or(Error::SizeOverflow)?;
        let cell_work = maximum_overlaps
            .checked_mul(MAX_CELL_COVERAGE_QUERIES)
            .and_then(|work| work.checked_add(FIXED_CELL_DESCRIPTOR_WORK))
            .ok_or(Error::SizeOverflow)?;
        let work = u64::try_from(sample_count)
            .map_err(|_| Error::SizeOverflow)?
            .checked_add(
                cell_count_u64
                    .checked_mul(cell_work)
                    .ok_or(Error::SizeOverflow)?,
            )
            .ok_or(Error::SizeOverflow)?;
        ensure_work_budget(work, budget)?;

        for (index, &sample) in luminance.iter().enumerate() {
            if index.is_multiple_of(CANCELLATION_INTERVAL) && cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if !sample.is_finite() || !(0.0..=1.0).contains(&sample) {
                return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
            }
        }

        let foreground = f64::from(foreground_luminance);
        let background = f64::from(background_luminance);
        let cell_width_usize = usize::try_from(cell_width).map_err(|_| Error::SizeOverflow)?;
        let cell_height_usize = usize::try_from(cell_height).map_err(|_| Error::SizeOverflow)?;
        let mut cell_coverage_sum = 0.0_f64;
        let mut gradient_energy = 0.0_f64;
        let mut orientation_energy = [0.0_f64; 4];
        let mut resample_work = 0_u64;
        let patch_area = patch_width
            .checked_mul(patch_height)
            .ok_or(Error::SizeOverflow)?;
        let mut coverage_integrator = CellCoverageIntegrator {
            luminance,
            patch_width: width,
            patch_width_u64: patch_width,
            patch_height_u64: patch_height,
            patch_area,
            cell_width: cell_width_u64,
            cell_height: cell_height_u64,
            foreground,
            background,
            cancellation,
            work: &mut resample_work,
        };
        for y in 0..cell_height_usize {
            for x in 0..cell_width_usize {
                let cell_index = y
                    .checked_mul(cell_width_usize)
                    .and_then(|row| row.checked_add(x))
                    .ok_or(Error::SizeOverflow)?;
                if cell_index.is_multiple_of(CANCELLATION_INTERVAL) && cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let cell_x = u64::try_from(x).map_err(|_| Error::SizeOverflow)?;
                let cell_y = u64::try_from(y).map_err(|_| Error::SizeOverflow)?;
                let center = coverage_integrator.coverage_at(cell_x, cell_y)?;
                cell_coverage_sum += center;
                let left = if x == 0 {
                    0.0
                } else {
                    coverage_integrator.coverage_at(cell_x - 1, cell_y)?
                };
                let right = if x + 1 == cell_width_usize {
                    0.0
                } else {
                    coverage_integrator.coverage_at(cell_x + 1, cell_y)?
                };
                let up = if y == 0 {
                    0.0
                } else {
                    coverage_integrator.coverage_at(cell_x, cell_y - 1)?
                };
                let down = if y + 1 == cell_height_usize {
                    0.0
                } else {
                    coverage_integrator.coverage_at(cell_x, cell_y + 1)?
                };
                let gx = right - left;
                let gy = down - up;
                let ax = gx.abs();
                let ay = gy.abs();
                let energy = ax + ay;
                gradient_energy += energy;
                accumulate_orientation(gx, gy, energy, &mut orientation_energy);
            }
        }
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }

        let orientation_total = orientation_energy.iter().sum::<f64>();
        let edge_orientation = if orientation_total == 0.0 {
            StructuralOrientation::default()
        } else {
            let inverse = 1.0 / orientation_total;
            StructuralOrientation {
                horizontal: (orientation_energy[0] * inverse) as f32,
                vertical: (orientation_energy[1] * inverse) as f32,
                diagonal_positive: (orientation_energy[2] * inverse) as f32,
                diagonal_negative: (orientation_energy[3] * inverse) as f32,
            }
        };
        let cell_count_f64 = cell_count as f64;
        let mean_coverage = (cell_coverage_sum / cell_count_f64).clamp(0.0, 1.0) as f32;
        let mean_gradient = (gradient_energy / (2.0 * cell_count_f64)).clamp(0.0, 1.0) as f32;
        if !mean_coverage.is_finite() || !mean_gradient.is_finite() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }

        Ok(Self {
            dimensions,
            cell_width,
            cell_height,
            mean_coverage,
            mean_gradient,
            edge_orientation,
        })
    }

    /// Returns the patch sample dimensions used to compute this descriptor.
    #[must_use]
    pub const fn dimensions(self) -> PatchDimensions {
        self.dimensions
    }

    /// Returns the normalized mean ink coverage in `[0, 1]`.
    #[must_use]
    pub const fn mean_coverage(self) -> f32 {
        self.mean_coverage
    }

    /// Returns mean absolute central-difference gradient per glyph-cell pixel in `[0, 1]`.
    #[must_use]
    pub const fn mean_gradient(self) -> f32 {
        self.mean_gradient
    }

    /// Returns normalized horizontal, vertical, and diagonal edge-orientation energy.
    #[must_use]
    pub const fn edge_orientation(self) -> StructuralOrientation {
        self.edge_orientation
    }
}

/// Normalized weights for tone/coverage, gradient/shape, and edge-orientation distances.
///
/// Every input weight must be finite and nonnegative, and at least one must be positive. The
/// stored weights are normalized to sum to one; each component is therefore in `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StructuralWeights {
    coverage: f32,
    gradient: f32,
    orientation: f32,
}

impl StructuralWeights {
    /// Validates and normalizes the three nonnegative feature weights.
    pub fn new(coverage: f32, gradient: f32, orientation: f32) -> Result<Self, Error> {
        if !coverage.is_finite()
            || !gradient.is_finite()
            || !orientation.is_finite()
            || coverage < 0.0
            || gradient < 0.0
            || orientation < 0.0
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let total = f64::from(coverage) + f64::from(gradient) + f64::from(orientation);
        if total <= 0.0 || !total.is_finite() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let normalize = |weight: f32| {
            if weight == 0.0 {
                0.0
            } else {
                (f64::from(weight) / total) as f32
            }
        };
        Ok(Self {
            coverage: normalize(coverage),
            gradient: normalize(gradient),
            orientation: normalize(orientation),
        })
    }

    /// Returns the normalized tone/coverage weight.
    #[must_use]
    pub const fn coverage(self) -> f32 {
        self.coverage
    }

    /// Returns the normalized gradient/shape weight.
    #[must_use]
    pub const fn gradient(self) -> f32 {
        self.gradient
    }

    /// Returns the normalized edge-orientation weight.
    #[must_use]
    pub const fn orientation(self) -> f32 {
        self.orientation
    }
}

impl Default for StructuralWeights {
    fn default() -> Self {
        Self {
            coverage: 0.5,
            gradient: 0.25,
            orientation: 0.25,
        }
    }
}

/// Validated patch geometry, normalized feature weights, and bounded candidate limit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StructuralSettings {
    patch_dimensions: PatchDimensions,
    max_candidates: usize,
    weights: StructuralWeights,
}

impl StructuralSettings {
    /// Creates structural settings with a candidate limit from one through 4096.
    ///
    /// The limit must also be no greater than the glyph-table size when a
    /// [`StructuralIndex`] is built.
    pub fn new(
        patch_dimensions: PatchDimensions,
        max_candidates: usize,
        weights: StructuralWeights,
    ) -> Result<Self, Error> {
        if max_candidates == 0 || max_candidates > MAX_STRUCTURAL_CANDIDATES {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            patch_dimensions,
            max_candidates,
            weights,
        })
    }

    /// Returns the patch sample dimensions expected by this index.
    #[must_use]
    pub const fn patch_dimensions(self) -> PatchDimensions {
        self.patch_dimensions
    }

    /// Returns the validated maximum number of shortlisted glyphs.
    #[must_use]
    pub const fn max_candidates(self) -> usize {
        self.max_candidates
    }

    /// Returns the normalized shortlist feature weights.
    #[must_use]
    pub const fn weights(self) -> StructuralWeights {
        self.weights
    }
}

/// SHA-256 identity of descriptor version, exact measured masks, patch geometry, and controls.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct StructuralIdentity([u8; 32]);

impl StructuralIdentity {
    /// Returns the digest bytes in canonical SHA-256 order.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

#[derive(Clone, Copy, Debug)]
struct IndexedGlyphDescriptor {
    descriptor: StructuralDescriptor,
    font_glyph_index: u16,
    scalar: u32,
}

/// Immutable bounded glyph descriptors reusable across target patches.
///
/// Build cost is charged for mask hashing and descriptor computation. Retained descriptor storage
/// and the index owner are checked against the supplied raster-byte budget. The index's identity
/// is a semantic cache key; this type does not create or retain a global cache.
#[derive(Debug)]
pub struct StructuralIndex {
    settings: StructuralSettings,
    cell_width: u32,
    cell_height: u32,
    identity: StructuralIdentity,
    glyphs: Vec<IndexedGlyphDescriptor>,
    retained_bytes: u64,
}

impl StructuralIndex {
    /// Builds descriptors from the immutable coverage masks in `glyphs`.
    ///
    /// A candidate limit larger than this table's glyph count is rejected rather than silently
    /// reduced. Work and complete retained index storage are preflighted before allocation.
    /// Cancellation is checked at glyph and bounded mask-scan intervals; errors never publish a
    /// partial index.
    pub fn build(
        glyphs: &GlyphTable,
        settings: StructuralSettings,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<Self, Error> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let records = glyphs.glyphs();
        if records.is_empty()
            || settings.max_candidates > records.len()
            || glyphs.cell_width() == 0
            || glyphs.cell_height() == 0
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let expected_mask_pixels = u64::from(glyphs.cell_width())
            .checked_mul(u64::from(glyphs.cell_height()))
            .ok_or(Error::SizeOverflow)?;
        let expected_mask_len =
            usize::try_from(expected_mask_pixels).map_err(|_| Error::SizeOverflow)?;
        let mut mask_pixels = 0_u64;
        for (index, glyph) in records.iter().enumerate() {
            if index.is_multiple_of(SHORTLIST_CANCELLATION_INTERVAL) && cancellation.is_cancelled()
            {
                return Err(Error::Cancelled);
            }
            if glyph.mask().len() != expected_mask_len
                || !valid_unit(glyph.mean_coverage())
                || !valid_orientation(structural_orientation(glyph.edge_orientation()))
            {
                return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
            }
            mask_pixels = mask_pixels
                .checked_add(u64::try_from(glyph.mask().len()).map_err(|_| Error::SizeOverflow)?)
                .ok_or(Error::SizeOverflow)?;
        }
        let pixel_work = mask_pixels
            .checked_mul(MASK_PIXEL_DESCRIPTOR_WORK)
            .ok_or(Error::SizeOverflow)?;
        let record_work = u64::try_from(records.len())
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(GLYPH_RECORD_DESCRIPTOR_WORK)
            .ok_or(Error::SizeOverflow)?;
        let work = pixel_work
            .checked_add(record_work)
            .ok_or(Error::SizeOverflow)?;
        ensure_work_budget(work, budget)?;

        let index_header_bytes =
            u64::try_from(size_of::<Self>()).map_err(|_| Error::SizeOverflow)?;
        let requested_descriptor_bytes = u64::try_from(records.len())
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(
                u64::try_from(size_of::<IndexedGlyphDescriptor>())
                    .map_err(|_| Error::SizeOverflow)?,
            )
            .ok_or(Error::SizeOverflow)?;
        let requested_index_bytes = requested_descriptor_bytes
            .checked_add(index_header_bytes)
            .ok_or(Error::SizeOverflow)?;
        ensure_raster_byte_budget(requested_index_bytes, budget)?;
        let descriptor_capacity = records.len();
        let mut descriptors = Vec::new();
        descriptors
            .try_reserve_exact(descriptor_capacity)
            .map_err(|_| Error::AllocationFailed)?;
        let descriptor_buffer_bytes = u64::try_from(descriptors.capacity())
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(
                u64::try_from(size_of::<IndexedGlyphDescriptor>())
                    .map_err(|_| Error::SizeOverflow)?,
            )
            .ok_or(Error::SizeOverflow)?;
        let retained_bytes = descriptor_buffer_bytes
            .checked_add(index_header_bytes)
            .ok_or(Error::SizeOverflow)?;
        ensure_raster_byte_budget(retained_bytes, budget)?;

        let mut mask_hash = Sha256::new();
        mask_hash.update(b"asciiwall-glyph-mask-set\0");
        mask_hash.update(glyphs.cell_width().to_le_bytes());
        mask_hash.update(glyphs.cell_height().to_le_bytes());
        mask_hash.update(
            u64::try_from(records.len())
                .map_err(|_| Error::SizeOverflow)?
                .to_le_bytes(),
        );
        let width = usize::try_from(glyphs.cell_width()).map_err(|_| Error::SizeOverflow)?;
        let height = usize::try_from(glyphs.cell_height()).map_err(|_| Error::SizeOverflow)?;
        for glyph in records {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let mask = glyph.mask();
            mask_hash.update((glyph.character() as u32).to_le_bytes());
            mask_hash.update(glyph.glyph_index().to_le_bytes());
            mask_hash.update(
                u64::try_from(mask.len())
                    .map_err(|_| Error::SizeOverflow)?
                    .to_le_bytes(),
            );
            for (chunk_index, chunk) in mask.chunks(CANCELLATION_INTERVAL).enumerate() {
                if chunk_index != 0 && cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                mask_hash.update(chunk);
            }
            let gradient = mean_mask_gradient(mask, width, height, cancellation)?;
            descriptors.push(IndexedGlyphDescriptor {
                descriptor: StructuralDescriptor {
                    dimensions: settings.patch_dimensions,
                    cell_width: glyphs.cell_width(),
                    cell_height: glyphs.cell_height(),
                    mean_coverage: glyph.mean_coverage(),
                    mean_gradient: gradient,
                    edge_orientation: structural_orientation(glyph.edge_orientation()),
                },
                font_glyph_index: glyph.glyph_index(),
                scalar: glyph.character() as u32,
            });
        }
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mask_fingerprint: [u8; 32] = mask_hash.finalize().into();
        let identity = structural_identity(mask_fingerprint, settings)?;
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }

        Ok(Self {
            settings,
            cell_width: glyphs.cell_width(),
            cell_height: glyphs.cell_height(),
            identity,
            retained_bytes,
            glyphs: descriptors,
        })
    }

    /// Returns the semantic cache identity for this measured glyph index and its controls.
    #[must_use]
    pub const fn identity(&self) -> StructuralIdentity {
        self.identity
    }

    /// Returns the number of measured glyph descriptors in this index.
    #[must_use]
    pub fn glyph_count(&self) -> usize {
        self.glyphs.len()
    }

    /// Ranks glyphs into caller-owned reusable scratch by normalized descriptor distance.
    ///
    /// Equal scores are ordered by font glyph index, Unicode scalar, then table position. The
    /// index and scratch bytes, plus a conservative bound for score/heap work, are checked against
    /// `budget` before ranking. Scratch is cleared and reused; the returned view borrows it and
    /// must not outlive the next call using that scratch. Cancellation is polled every 64 glyphs
    /// and before the complete shortlist is published.
    pub fn shortlist<'a>(
        &self,
        target: &StructuralDescriptor,
        scratch: &'a mut StructuralScratch,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<StructuralShortlist<'a>, Error> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if target.dimensions != self.settings.patch_dimensions
            || target.cell_width != self.cell_width
            || target.cell_height != self.cell_height
            || !valid_unit(target.mean_coverage)
            || !valid_unit(target.mean_gradient)
            || !valid_orientation(target.edge_orientation)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }

        let candidate_count = self.settings.max_candidates;
        if scratch.max_candidates < candidate_count {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let retained_bytes = self
            .retained_bytes
            .checked_add(scratch.retained_bytes)
            .ok_or(Error::SizeOverflow)?;
        ensure_raster_byte_budget(retained_bytes, budget)?;
        let log_candidates = ceil_log2(candidate_count);
        let scan_work = u64::try_from(self.glyphs.len())
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(
                4_u64
                    .checked_add(log_candidates.checked_mul(2).ok_or(Error::SizeOverflow)?)
                    .ok_or(Error::SizeOverflow)?,
            )
            .ok_or(Error::SizeOverflow)?;
        let sort_work = u64::try_from(candidate_count)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(ceil_log2(candidate_count))
            .ok_or(Error::SizeOverflow)?;
        ensure_work_budget(
            scan_work
                .checked_add(sort_work)
                .ok_or(Error::SizeOverflow)?,
            budget,
        )?;
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }

        scratch.heap.clear();
        scratch.candidates.clear();
        let weights = self.settings.weights;
        for (table_index, measured) in self.glyphs.iter().enumerate() {
            if table_index.is_multiple_of(SHORTLIST_CANCELLATION_INTERVAL)
                && cancellation.is_cancelled()
            {
                scratch.heap.clear();
                scratch.candidates.clear();
                return Err(Error::Cancelled);
            }
            let score = descriptor_distance(target, &measured.descriptor, weights);
            if !score.is_finite() || !(0.0..=1.0).contains(&score) {
                scratch.heap.clear();
                scratch.candidates.clear();
                return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
            }
            let candidate = StructuralCandidate {
                table_index: u32::try_from(table_index).map_err(|_| Error::SizeOverflow)?,
                score,
                font_glyph_index: measured.font_glyph_index,
                scalar: measured.scalar,
            };
            if scratch.heap.len() < candidate_count {
                scratch.heap.push(candidate);
            } else if scratch.heap.peek().is_some_and(|worst| candidate < *worst) {
                let _ = scratch.heap.pop();
                scratch.heap.push(candidate);
            }
        }
        if cancellation.is_cancelled() {
            scratch.heap.clear();
            scratch.candidates.clear();
            return Err(Error::Cancelled);
        }
        finalize_shortlist(scratch, self.identity, cancellation)
    }
}

fn finalize_shortlist<'a>(
    scratch: &'a mut StructuralScratch,
    identity: StructuralIdentity,
    cancellation: &CancellationToken,
) -> Result<StructuralShortlist<'a>, Error> {
    scratch.candidates.extend(scratch.heap.iter().copied());
    scratch.candidates.sort_unstable();
    if scratch.candidates.is_empty() {
        scratch.heap.clear();
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    if cancellation.is_cancelled() {
        scratch.heap.clear();
        scratch.candidates.clear();
        return Err(Error::Cancelled);
    }
    Ok(StructuralShortlist {
        identity,
        candidates: &scratch.candidates,
    })
}

/// Caller-owned rank buffers that `StructuralIndex::shortlist` reuses across target patches.
#[derive(Debug)]
pub struct StructuralScratch {
    max_candidates: usize,
    retained_bytes: u64,
    heap: BinaryHeap<StructuralCandidate>,
    candidates: Vec<StructuralCandidate>,
}

impl StructuralScratch {
    /// Allocates reusable candidate/ranking buffers for one through 4096 candidates.
    ///
    /// Both buffers and owner metadata are checked against the raster-byte budget before and after
    /// reservation. The limit must be at least as large as the index's configured candidate cap.
    pub fn new(
        max_candidates: usize,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<Self, Error> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if max_candidates == 0 || max_candidates > MAX_STRUCTURAL_CANDIDATES {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let candidate_bytes = u64::try_from(max_candidates)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(
                u64::try_from(size_of::<StructuralCandidate>()).map_err(|_| Error::SizeOverflow)?,
            )
            .ok_or(Error::SizeOverflow)?;
        let scratch_header_bytes =
            u64::try_from(size_of::<Self>()).map_err(|_| Error::SizeOverflow)?;
        let requested_bytes = candidate_bytes
            .checked_mul(2)
            .and_then(|bytes| bytes.checked_add(scratch_header_bytes))
            .ok_or(Error::SizeOverflow)?;
        ensure_raster_byte_budget(requested_bytes, budget)?;

        let mut heap_storage = Vec::new();
        heap_storage
            .try_reserve_exact(max_candidates)
            .map_err(|_| Error::AllocationFailed)?;
        let heap = BinaryHeap::from(heap_storage);
        let mut candidates = Vec::new();
        candidates
            .try_reserve_exact(max_candidates)
            .map_err(|_| Error::AllocationFailed)?;
        let buffer_bytes = u64::try_from(heap.capacity())
            .map_err(|_| Error::SizeOverflow)?
            .checked_add(u64::try_from(candidates.capacity()).map_err(|_| Error::SizeOverflow)?)
            .and_then(|capacity| {
                capacity.checked_mul(u64::try_from(size_of::<StructuralCandidate>()).ok()?)
            })
            .ok_or(Error::SizeOverflow)?;
        let retained_bytes = buffer_bytes
            .checked_add(scratch_header_bytes)
            .ok_or(Error::SizeOverflow)?;
        ensure_raster_byte_budget(retained_bytes, budget)?;
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(Self {
            max_candidates,
            retained_bytes,
            heap,
            candidates,
        })
    }

    /// Returns the maximum candidate count supported by these reusable buffers.
    #[must_use]
    pub const fn max_candidates(&self) -> usize {
        self.max_candidates
    }
}

/// A table-position glyph and its normalized descriptor shortlist score.
///
/// Scores are finite values in `[0, 1]`; lower is a closer descriptor match. The table index is
/// the position in the exact mask-set identity used to build the originating [`StructuralIndex`].
#[derive(Clone, Copy, Debug)]
pub struct StructuralCandidate {
    table_index: u32,
    score: f32,
    font_glyph_index: u16,
    scalar: u32,
}

impl StructuralCandidate {
    /// Returns the glyph's zero-based position in the measured [`GlyphTable`].
    #[must_use]
    pub const fn table_index(self) -> u32 {
        self.table_index
    }

    /// Returns this candidate's normalized descriptor distance in `[0, 1]`.
    #[must_use]
    pub const fn score(self) -> f32 {
        self.score
    }

    /// Returns the font-internal glyph index used for deterministic tie-breaking.
    #[must_use]
    pub const fn font_glyph_index(self) -> u16 {
        self.font_glyph_index
    }

    /// Returns the Unicode scalar used for deterministic tie-breaking.
    #[must_use]
    pub const fn scalar(self) -> u32 {
        self.scalar
    }
}

impl PartialEq for StructuralCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for StructuralCandidate {}

impl PartialOrd for StructuralCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for StructuralCandidate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.score
            .total_cmp(&other.score)
            .then_with(|| self.font_glyph_index.cmp(&other.font_glyph_index))
            .then_with(|| self.scalar.cmp(&other.scalar))
            .then_with(|| self.table_index.cmp(&other.table_index))
    }
}

/// Borrowed stable shortlist result tied to the identity that produced it.
///
/// The candidate slice is backed by caller-owned [`StructuralScratch`] and is valid only until
/// that scratch is reused or dropped.
#[derive(Debug)]
pub struct StructuralShortlist<'a> {
    identity: StructuralIdentity,
    candidates: &'a [StructuralCandidate],
}

impl StructuralShortlist<'_> {
    /// Returns the structural cache identity associated with these candidates.
    #[must_use]
    pub const fn identity(&self) -> StructuralIdentity {
        self.identity
    }

    /// Returns candidates in ascending score and deterministic tie-break order.
    #[must_use]
    pub const fn candidates(&self) -> &[StructuralCandidate] {
        self.candidates
    }
}

fn structural_identity(
    mask_fingerprint: [u8; 32],
    settings: StructuralSettings,
) -> Result<StructuralIdentity, Error> {
    let mut hash = Sha256::new();
    hash.update(b"asciiwall-structural-index\0");
    hash.update(DESCRIPTOR_VERSION.to_le_bytes());
    hash.update(mask_fingerprint);
    hash.update(settings.patch_dimensions.width().to_le_bytes());
    hash.update(settings.patch_dimensions.height().to_le_bytes());
    hash.update(
        u64::try_from(settings.max_candidates)
            .map_err(|_| Error::SizeOverflow)?
            .to_le_bytes(),
    );
    hash.update(settings.weights.coverage.to_bits().to_le_bytes());
    hash.update(settings.weights.gradient.to_bits().to_le_bytes());
    hash.update(settings.weights.orientation.to_bits().to_le_bytes());
    Ok(StructuralIdentity(hash.finalize().into()))
}

fn descriptor_distance(
    target: &StructuralDescriptor,
    glyph: &StructuralDescriptor,
    weights: StructuralWeights,
) -> f32 {
    let coverage_distance = (target.mean_coverage - glyph.mean_coverage).abs() as f64;
    let gradient_distance = (target.mean_gradient - glyph.mean_gradient).abs() as f64;
    let orientation_distance =
        orientation_distance(target.edge_orientation, glyph.edge_orientation);
    let weight_total =
        f64::from(weights.coverage) + f64::from(weights.gradient) + f64::from(weights.orientation);
    let weighted = (coverage_distance * f64::from(weights.coverage)
        + gradient_distance * f64::from(weights.gradient)
        + orientation_distance * f64::from(weights.orientation))
        / weight_total;
    weighted.clamp(0.0, 1.0) as f32
}

fn orientation_distance(left: StructuralOrientation, right: StructuralOrientation) -> f64 {
    let left_values = orientation_components(left);
    let right_values = orientation_components(right);
    let left_total = left_values.iter().sum::<f64>();
    let right_total = right_values.iter().sum::<f64>();
    match (left_total == 0.0, right_total == 0.0) {
        (true, true) => 0.0,
        (true, false) | (false, true) => 1.0,
        (false, false) => left_values
            .iter()
            .zip(right_values)
            .map(|(left, right)| (*left - right).abs())
            .sum::<f64>()
            .mul_add(0.5, 0.0)
            .clamp(0.0, 1.0),
    }
}

fn structural_orientation(orientation: GlyphEdgeOrientation) -> StructuralOrientation {
    StructuralOrientation {
        horizontal: orientation.horizontal(),
        vertical: orientation.vertical(),
        diagonal_positive: orientation.diagonal_positive(),
        diagonal_negative: orientation.diagonal_negative(),
    }
}

fn orientation_components(orientation: StructuralOrientation) -> [f64; 4] {
    [
        f64::from(orientation.horizontal()),
        f64::from(orientation.vertical()),
        f64::from(orientation.diagonal_positive()),
        f64::from(orientation.diagonal_negative()),
    ]
}

fn valid_orientation(orientation: StructuralOrientation) -> bool {
    let values = orientation_components(orientation);
    if values
        .iter()
        .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
    {
        return false;
    }
    let total = values.iter().sum::<f64>();
    total == 0.0 || (total - 1.0).abs() <= 0.001
}

fn valid_unit(value: f32) -> bool {
    value.is_finite() && (0.0..=1.0).contains(&value)
}

fn mean_mask_gradient(
    mask: &[u8],
    width: usize,
    height: usize,
    cancellation: &CancellationToken,
) -> Result<f32, Error> {
    let expected = width.checked_mul(height).ok_or(Error::SizeOverflow)?;
    if expected == 0 || mask.len() != expected {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    let mut energy_sum = 0.0_f64;
    for y in 0..height {
        for x in 0..width {
            let index = y * width + x;
            if index.is_multiple_of(CANCELLATION_INTERVAL) && cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let left = if x == 0 {
                0.0
            } else {
                f64::from(mask[y * width + x - 1]) / 255.0
            };
            let right = if x + 1 == width {
                0.0
            } else {
                f64::from(mask[y * width + x + 1]) / 255.0
            };
            let up = if y == 0 {
                0.0
            } else {
                f64::from(mask[(y - 1) * width + x]) / 255.0
            };
            let down = if y + 1 == height {
                0.0
            } else {
                f64::from(mask[(y + 1) * width + x]) / 255.0
            };
            energy_sum += (right - left).abs() + (down - up).abs();
        }
    }
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok((energy_sum / (2.0 * expected as f64)).clamp(0.0, 1.0) as f32)
}

fn ceil_div(value: u64, divisor: u64) -> Result<u64, Error> {
    let adjusted = value
        .checked_add(divisor.checked_sub(1).ok_or(Error::SizeOverflow)?)
        .ok_or(Error::SizeOverflow)?;
    Ok(adjusted / divisor)
}

fn max_resample_overlaps(patch_samples: u64, cell_pixels: u64) -> Result<u64, Error> {
    ceil_div(patch_samples, cell_pixels)?
        .checked_add(1)
        .ok_or(Error::SizeOverflow)
}

struct CellCoverageIntegrator<'a> {
    luminance: &'a [f32],
    patch_width: usize,
    patch_width_u64: u64,
    patch_height_u64: u64,
    patch_area: u64,
    cell_width: u64,
    cell_height: u64,
    foreground: f64,
    background: f64,
    cancellation: &'a CancellationToken,
    work: &'a mut u64,
}

impl CellCoverageIntegrator<'_> {
    fn coverage_at(&mut self, cell_x: u64, cell_y: u64) -> Result<f64, Error> {
        let target_x0 = cell_x
            .checked_mul(self.patch_width_u64)
            .ok_or(Error::SizeOverflow)?;
        let target_x1 = cell_x
            .checked_add(1)
            .and_then(|edge| edge.checked_mul(self.patch_width_u64))
            .ok_or(Error::SizeOverflow)?;
        let target_y0 = cell_y
            .checked_mul(self.patch_height_u64)
            .ok_or(Error::SizeOverflow)?;
        let target_y1 = cell_y
            .checked_add(1)
            .and_then(|edge| edge.checked_mul(self.patch_height_u64))
            .ok_or(Error::SizeOverflow)?;
        let source_x_start = target_x0 / self.cell_width;
        let source_x_end = ceil_div(target_x1, self.cell_width)?.min(self.patch_width_u64);
        let source_y_start = target_y0 / self.cell_height;
        let source_y_end = ceil_div(target_y1, self.cell_height)?.min(self.patch_height_u64);
        let mut weighted_coverage = 0.0_f64;

        for source_y in source_y_start..source_y_end {
            let sample_y0 = source_y
                .checked_mul(self.cell_height)
                .ok_or(Error::SizeOverflow)?;
            let sample_y1 = source_y
                .checked_add(1)
                .and_then(|edge| edge.checked_mul(self.cell_height))
                .ok_or(Error::SizeOverflow)?;
            let overlap_y = target_y1.min(sample_y1) - target_y0.max(sample_y0);
            for source_x in source_x_start..source_x_end {
                if (*self.work).is_multiple_of(CANCELLATION_INTERVAL as u64)
                    && self.cancellation.is_cancelled()
                {
                    return Err(Error::Cancelled);
                }
                *self.work = (*self.work).checked_add(1).ok_or(Error::SizeOverflow)?;
                let sample_x0 = source_x
                    .checked_mul(self.cell_width)
                    .ok_or(Error::SizeOverflow)?;
                let sample_x1 = source_x
                    .checked_add(1)
                    .and_then(|edge| edge.checked_mul(self.cell_width))
                    .ok_or(Error::SizeOverflow)?;
                let overlap_x = target_x1.min(sample_x1) - target_x0.max(sample_x0);
                let source_y_index = usize::try_from(source_y).map_err(|_| Error::SizeOverflow)?;
                let source_x_index = usize::try_from(source_x).map_err(|_| Error::SizeOverflow)?;
                let sample_index = source_y_index
                    .checked_mul(self.patch_width)
                    .and_then(|row| row.checked_add(source_x_index))
                    .ok_or(Error::SizeOverflow)?;
                let coverage = ((f64::from(self.luminance[sample_index]) - self.background)
                    / (self.foreground - self.background))
                    .clamp(0.0, 1.0);
                weighted_coverage += coverage * (overlap_x * overlap_y) as f64;
            }
        }
        Ok((weighted_coverage / self.patch_area as f64).clamp(0.0, 1.0))
    }
}

fn accumulate_orientation(gx: f64, gy: f64, energy: f64, bins: &mut [f64; 4]) {
    if energy == 0.0 {
        return;
    }
    let ax = gx.abs();
    let ay = gy.abs();
    if ax > ay * 2.0 {
        bins[1] += energy;
    } else if ay > ax * 2.0 {
        bins[0] += energy;
    } else if gx * gy < 0.0 {
        bins[2] += energy;
    } else {
        bins[3] += energy;
    }
}

fn ceil_log2(value: usize) -> u64 {
    if value <= 1 {
        0
    } else {
        u64::from(usize::BITS - (value - 1).leading_zeros())
    }
}

fn ensure_work_budget(work: u64, budget: &Budget) -> Result<(), Error> {
    if work > budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    Ok(())
}

fn ensure_raster_byte_budget(bytes: u64, budget: &Budget) -> Result<(), Error> {
    if isize::try_from(bytes).is_err() {
        return Err(Error::SizeOverflow);
    }
    if bytes > budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_at_final_publication_boundary_discards_sorted_candidates() {
        let mut heap = BinaryHeap::new();
        heap.push(StructuralCandidate {
            table_index: 0,
            score: 0.0,
            font_glyph_index: 1,
            scalar: 'A' as u32,
        });
        let mut candidates = Vec::new();
        candidates
            .try_reserve_exact(1)
            .expect("test shortlist storage allocates");
        let mut scratch = StructuralScratch {
            max_candidates: 1,
            retained_bytes: 0,
            heap,
            candidates,
        };
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        assert_eq!(
            finalize_shortlist(&mut scratch, StructuralIdentity([0; 32]), &cancellation)
                .expect_err("cancelled shortlist is not published"),
            Error::Cancelled
        );
        assert!(scratch.heap.is_empty());
        assert!(scratch.candidates.is_empty());
    }
}
