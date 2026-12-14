//! Logarithmic, exact replacement for per-cell `match_coverage` scans (MON-004).
//!
//! Live rendering uses the full printable-ASCII glyph table, so scanning every glyph for every
//! cell multiplies work by the repertoire size. The index sorts the table's distinct coverage
//! values once and answers each query with a binary search, returning exactly the glyph
//! `ascii_convert::match_coverage` would: the nearest mean coverage, ties broken by the
//! smallest `(glyph_index, scalar)` key.

use ascii_convert::GlyphTable;
use ascii_core::{Error, MalformedReason};

#[derive(Clone, Copy, Debug)]
struct Entry {
    coverage: f64,
    key: (u16, u32),
    position: u32,
}

/// Sorted coverage lookup for one immutable glyph table.
#[derive(Clone, Debug, Default)]
pub(crate) struct CoverageIndex {
    entries: Vec<Entry>,
}

/// Logical bytes held per glyph by the index.
pub(crate) const COVERAGE_INDEX_BYTES_PER_GLYPH: u64 = core::mem::size_of::<Entry>() as u64;

impl CoverageIndex {
    /// An unbuilt index; every query falls back to a full scan until [`Self::build`].
    pub(crate) const fn empty() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(crate) fn is_built(&self) -> bool {
        !self.entries.is_empty()
    }

    /// `nearest` when built, otherwise the reference scan.
    pub(crate) fn nearest_or_scan(&self, table: &GlyphTable, target: f64) -> Result<u32, Error> {
        if self.is_built() {
            self.nearest(target)
        } else {
            ascii_convert::match_coverage(table, target)
        }
    }
    /// Builds the index; one allocation sized to the table.
    pub(crate) fn build(table: &GlyphTable) -> Result<Self, Error> {
        let glyphs = table.glyphs();
        let mut entries: Vec<Entry> = Vec::new();
        entries
            .try_reserve_exact(glyphs.len())
            .map_err(|_| Error::AllocationFailed)?;
        for (position, glyph) in glyphs.iter().enumerate() {
            let coverage = f64::from(glyph.mean_coverage());
            if !coverage.is_finite() || !(0.0..=1.0).contains(&coverage) {
                return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
            }
            entries.push(Entry {
                coverage,
                key: (glyph.glyph_index(), glyph.character() as u32),
                position: u32::try_from(position).map_err(|_| Error::SizeOverflow)?,
            });
        }
        if entries.is_empty() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        entries.sort_by(|a, b| a.coverage.total_cmp(&b.coverage).then(a.key.cmp(&b.key)));
        // Keep only the winning (smallest key) glyph of each distinct coverage.
        entries.dedup_by(|later, earlier| later.coverage == earlier.coverage);
        Ok(Self { entries })
    }

    /// Binary-search steps per query, for work accounting.
    pub(crate) fn query_cost(glyph_count: usize) -> u64 {
        u64::from(usize::BITS - glyph_count.max(1).leading_zeros()) + 2
    }

    /// The table position `match_coverage` returns for `target`.
    pub(crate) fn nearest(&self, target: f64) -> Result<u32, Error> {
        if !target.is_finite() || !(0.0..=1.0).contains(&target) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let upper = self
            .entries
            .partition_point(|entry| entry.coverage < target);
        let candidate = |index: usize| self.entries.get(index).copied();
        let best = match (upper.checked_sub(1).and_then(candidate), candidate(upper)) {
            (Some(low), Some(high)) => {
                let (low_distance, high_distance) = (target - low.coverage, high.coverage - target);
                if low_distance < high_distance
                    || (low_distance == high_distance && low.key < high.key)
                {
                    low
                } else {
                    high
                }
            }
            (Some(only), None) | (None, Some(only)) => only,
            (None, None) => return Err(Error::Malformed(MalformedReason::InvalidConfiguration)),
        };
        Ok(best.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(dead_code)]
    mod cell_font {
        include!("../../ascii-render/examples/support/cell_font.rs");
    }

    #[test]
    fn index_matches_the_reference_scan_exactly() {
        let table = ascii_convert::build_glyph_table(
            &cell_font::cell_font_v2(),
            &ascii_convert::GlyphRepertoire::new(cell_font::CELL_FONT_V2_CHARACTERS).unwrap(),
            &ascii_convert::GlyphConfig::new(13.0, 8, 16, 12).unwrap(),
            &ascii_core::Budget::new(16 << 20, 16 << 20, 16 << 20),
            &ascii_core::CancellationToken::new(),
        )
        .unwrap();
        let index = CoverageIndex::build(&table).unwrap();
        for step in 0..=20_000 {
            let target = f64::from(step) / 20_000.0;
            assert_eq!(
                index.nearest(target).unwrap(),
                ascii_convert::match_coverage(&table, target).unwrap(),
                "target {target}"
            );
        }
        for glyph in table.glyphs() {
            let exact = f64::from(glyph.mean_coverage());
            assert_eq!(
                index.nearest(exact).unwrap(),
                ascii_convert::match_coverage(&table, exact).unwrap()
            );
        }
        assert!(index.nearest(f64::NAN).is_err());
        assert!(index.nearest(1.5).is_err());
    }
}
