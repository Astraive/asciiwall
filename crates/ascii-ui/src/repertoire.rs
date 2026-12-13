//! Repertoire editor model (FNT-002 consumer).
//!
//! The model holds a draft list of candidate glyphs and, for each entry, shows exactly what the
//! engine reports through [`ascii_convert::inspect_repertoire`]: the matcher-identical raster mask
//! and coverage, the preserved blank space, explicit unavailable/invisible/multi-cell states and
//! a reason for every rejected entry. It owns no rasterization or validation of its own, so the
//! editor cannot accept an entry the matcher would refuse, and a rejected control sequence is
//! only ever shown as a code point.

use std::sync::Arc;

use ascii_convert::{
    GlyphConfig, GlyphPreview, GlyphPreviewStatus, GlyphRepertoire, GlyphRepertoirePreset,
    RepertoireEntryReport, inspect_repertoire,
};
use ascii_core::{Budget, CancellationToken, Error, GlyphFailureReason};

/// What the editor shows for one draft entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowState {
    /// A visible glyph the font supplies within one cell.
    Ready,
    /// The preserved space: available, intentionally blank.
    Blank,
    /// The font has the glyph but it rasterizes to nothing at this size.
    Invisible,
    /// The selected font has no glyph for this scalar; nothing is substituted.
    Unavailable,
    /// The glyph's advance exceeds the configured single cell.
    MultiCell,
    /// The scalar cannot belong to a strict single-cell repertoire.
    Rejected(GlyphFailureReason),
}

impl RowState {
    /// True when the matcher could not use this entry as written.
    #[must_use]
    pub const fn blocks_apply(self) -> bool {
        matches!(
            self,
            Self::Unavailable | Self::MultiCell | Self::Rejected(_)
        )
    }

    /// Plain-language explanation shown next to the row.
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            Self::Ready => "Available in the selected font and fits one cell.",
            Self::Blank => "Space is kept as an intentional blank cell.",
            Self::Invisible => {
                "The font has this glyph but it draws nothing at this size; matching cannot show it."
            }
            Self::Unavailable => {
                "The selected font has no glyph for this character; no substitute is drawn."
            }
            Self::MultiCell => "This glyph is wider than one cell in the selected font.",
            Self::Rejected(GlyphFailureReason::DuplicateScalar) => {
                "Already in the repertoire; each character can appear once."
            }
            Self::Rejected(_) => {
                "Not allowed: only printable ASCII, block elements and Braille patterns fit one cell."
            }
        }
    }
}

/// One row of the editor list, in draft order.
#[derive(Clone, Debug, PartialEq)]
pub struct RepertoireRow {
    index: usize,
    character: char,
    state: RowState,
    coverage: Option<f32>,
    mask: Option<Vec<u8>>,
    cell: (u32, u32),
}

impl RepertoireRow {
    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }

    #[must_use]
    pub const fn state(&self) -> RowState {
        self.state
    }

    /// The scalar of an accepted entry. Rejected entries return `None` so the editor can never
    /// draw a control or bidi scalar.
    #[must_use]
    pub const fn glyph(&self) -> Option<char> {
        if matches!(self.state, RowState::Rejected(_)) {
            None
        } else {
            Some(self.character)
        }
    }

    /// Safe display text: the glyph, `space`, or the code point of a rejected entry.
    #[must_use]
    pub fn label(&self) -> String {
        match (self.state, self.character) {
            (RowState::Rejected(_), character) => format!("U+{:04X}", u32::from(character)),
            (_, ' ') => "space".to_owned(),
            (_, character) => character.to_string(),
        }
    }

    /// Mean coverage of the matcher mask, absent for unavailable, multi-cell or rejected rows.
    #[must_use]
    pub const fn coverage(&self) -> Option<f32> {
        self.coverage
    }

    /// Row-major 8-bit coverage identical to the matcher mask (`cell().0` columns).
    #[must_use]
    pub fn mask(&self) -> Option<&[u8]> {
        self.mask.as_deref()
    }

    /// Cell width and height of the mask.
    #[must_use]
    pub const fn cell(&self) -> (u32, u32) {
        self.cell
    }
}

/// Counts for the editor's status line.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RepertoireSummary {
    pub entries: usize,
    pub ready: usize,
    pub blank: usize,
    pub invisible: usize,
    pub unavailable: usize,
    pub multi_cell: usize,
    pub rejected: usize,
}

/// Why the draft cannot be applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplyError {
    /// The draft changed since the last successful refresh.
    Stale,
    /// There is nothing to apply.
    Empty,
    /// The first entry the matcher could not use.
    Blocked { index: usize, state: RowState },
    /// The engine refused the repertoire after the editor accepted it.
    Engine(Error),
}

/// Draft repertoire plus the engine's per-entry report for the selected font.
#[derive(Clone, Debug)]
pub struct RepertoireEditor {
    font: Arc<[u8]>,
    geometry: GlyphConfig,
    draft: String,
    rows: Vec<RepertoireRow>,
    stale: bool,
}

impl RepertoireEditor {
    #[must_use]
    pub fn new(font: Arc<[u8]>, geometry: GlyphConfig) -> Self {
        Self {
            font,
            geometry,
            draft: String::new(),
            rows: Vec::new(),
            stale: false,
        }
    }

    #[must_use]
    pub fn draft(&self) -> &str {
        &self.draft
    }

    /// Replaces the draft text. Rows keep the last successful report until [`Self::refresh`].
    pub fn set_draft(&mut self, text: &str) {
        if self.draft != text {
            text.clone_into(&mut self.draft);
            self.stale = true;
        }
    }

    /// Replaces the draft with a curated repertoire.
    pub fn load_preset(&mut self, preset: GlyphRepertoirePreset) -> Result<(), Error> {
        let text: String = GlyphRepertoire::from_preset(preset)?
            .characters()
            .iter()
            .collect();
        self.set_draft(&text);
        Ok(())
    }

    /// Switches the preview font or cell geometry; the previous report is stale.
    pub fn set_font(&mut self, font: Arc<[u8]>, geometry: GlyphConfig) {
        self.font = font;
        self.geometry = geometry;
        self.stale = true;
    }

    #[must_use]
    pub const fn is_stale(&self) -> bool {
        self.stale
    }

    #[must_use]
    pub fn rows(&self) -> &[RepertoireRow] {
        &self.rows
    }

    /// Re-inspects the draft. On failure (cancellation, resource limit, unreadable font) the
    /// previous rows stay visible and the model stays stale; nothing partial is published.
    pub fn refresh(
        &mut self,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<&[RepertoireRow], Error> {
        let reports = inspect_repertoire(
            &self.font,
            &self.draft,
            &self.geometry,
            budget,
            cancellation,
        )?;
        self.rows = reports
            .into_iter()
            .enumerate()
            .map(|(index, report)| row_from(index, report, self.geometry))
            .collect();
        self.stale = false;
        Ok(&self.rows)
    }

    #[must_use]
    pub fn summary(&self) -> RepertoireSummary {
        let mut summary = RepertoireSummary::default();
        for row in &self.rows {
            summary.entries += 1;
            match row.state {
                RowState::Ready => summary.ready += 1,
                RowState::Blank => summary.blank += 1,
                RowState::Invisible => summary.invisible += 1,
                RowState::Unavailable => summary.unavailable += 1,
                RowState::MultiCell => summary.multi_cell += 1,
                RowState::Rejected(_) => summary.rejected += 1,
            }
        }
        summary
    }

    /// True when the refreshed draft is non-empty and every entry is usable by the matcher.
    /// Invisible entries are allowed but remain flagged.
    #[must_use]
    pub fn can_apply(&self) -> bool {
        self.apply().is_ok()
    }

    /// Builds the strict repertoire the matcher and glyph-table builder will use.
    pub fn apply(&self) -> Result<GlyphRepertoire, ApplyError> {
        if self.stale {
            return Err(ApplyError::Stale);
        }
        if self.rows.is_empty() {
            return Err(ApplyError::Empty);
        }
        if let Some(row) = self.rows.iter().find(|row| row.state.blocks_apply()) {
            return Err(ApplyError::Blocked {
                index: row.index,
                state: row.state,
            });
        }
        let text: String = self.rows.iter().map(|row| row.character).collect();
        GlyphRepertoire::new(&text).map_err(ApplyError::Engine)
    }
}

fn row_from(index: usize, report: RepertoireEntryReport, geometry: GlyphConfig) -> RepertoireRow {
    let cell = (geometry.cell_width(), geometry.cell_height());
    match report {
        RepertoireEntryReport::Rejected {
            index,
            character,
            reason,
        } => RepertoireRow {
            index,
            character,
            state: RowState::Rejected(reason),
            coverage: None,
            mask: None,
            cell,
        },
        RepertoireEntryReport::Accepted(preview) => {
            let character = preview.character();
            let state = state_of(&preview);
            RepertoireRow {
                index,
                character,
                state,
                coverage: preview.mean_coverage(),
                mask: preview.mask().map(<[u8]>::to_vec),
                cell: (preview.cell_width(), preview.cell_height()),
            }
        }
    }
}

fn state_of(preview: &GlyphPreview) -> RowState {
    match preview.status() {
        GlyphPreviewStatus::Available if preview.character() == ' ' => RowState::Blank,
        GlyphPreviewStatus::Available => RowState::Ready,
        GlyphPreviewStatus::Invisible => RowState::Invisible,
        GlyphPreviewStatus::Unavailable => RowState::Unavailable,
        GlyphPreviewStatus::MultiCell => RowState::MultiCell,
    }
}
