//! FNT-002 editor consumer: previews, coverage and rejections come straight from the engine.

use std::sync::Arc;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphRepertoirePreset, build_glyph_table};
use ascii_core::{Budget, BudgetKind, CancellationToken, Error, GlyphFailureReason};
use ascii_ui::{ApplyError, RepertoireEditor, RowState};

#[allow(dead_code)]
#[path = "../../ascii-convert/tests/support/mod.rs"]
mod support;

use support::repertoire_font::{complete_repertoire_font, sparse_ascii_font};

fn budget() -> Budget {
    Budget::new(1024, 128 * 1024 * 1024, 200_000_000)
}

fn geometry() -> GlyphConfig {
    GlyphConfig::new(8.0, 8, 12, 9).unwrap()
}

fn editor(font: Vec<u8>) -> RepertoireEditor {
    RepertoireEditor::new(Arc::from(font), geometry())
}

#[test]
fn rows_equal_the_matcher_masks_and_preserve_space() {
    let font = complete_repertoire_font(None);
    let mut editor = editor(font.clone());
    editor.set_draft("A \u{2588}\u{2801}");
    assert!(editor.is_stale());
    assert!(!editor.can_apply(), "a stale draft cannot be applied");
    editor
        .refresh(&budget(), &CancellationToken::new())
        .unwrap();
    assert!(!editor.is_stale());

    let repertoire = GlyphRepertoire::new("A \u{2588}\u{2801}").unwrap();
    let table = build_glyph_table(
        &font,
        &repertoire,
        &geometry(),
        &budget(),
        &CancellationToken::new(),
    )
    .unwrap();
    let rows = editor.rows();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1].state(), RowState::Blank);
    assert_eq!(rows[1].label(), "space");
    assert_eq!(rows[1].coverage(), Some(0.0));
    assert!(rows[1].mask().unwrap().iter().all(|&value| value == 0));
    for row in rows {
        let character = row.glyph().unwrap();
        let record = table
            .glyphs()
            .iter()
            .find(|record| record.character() == character)
            .unwrap();
        assert_eq!(row.mask(), Some(record.mask()), "{character:?}");
        assert_eq!(row.coverage(), Some(record.mean_coverage()));
        assert_eq!(row.cell(), (8, 12));
    }
    assert_eq!(rows[0].state(), RowState::Ready);
    let summary = editor.summary();
    assert_eq!((summary.entries, summary.ready, summary.blank), (4, 3, 1));
    assert!(editor.can_apply());
    assert_eq!(
        editor.apply().unwrap().characters(),
        repertoire.characters()
    );
}

#[test]
fn rejected_entries_show_a_code_point_reason_and_block_apply() {
    let mut editor = editor(complete_repertoire_font(None));
    editor.set_draft("A\u{1b}A\u{754c}\u{202e}");
    editor
        .refresh(&budget(), &CancellationToken::new())
        .unwrap();
    let rows = editor.rows();
    assert_eq!(rows.len(), 5);
    assert_eq!(
        rows[1].state(),
        RowState::Rejected(GlyphFailureReason::UnsupportedScalar)
    );
    assert_eq!(rows[1].label(), "U+001B");
    assert_eq!(rows[1].glyph(), None);
    assert!(rows[1].mask().is_none());
    assert_eq!(
        rows[2].state(),
        RowState::Rejected(GlyphFailureReason::DuplicateScalar)
    );
    assert_eq!(rows[3].label(), "U+754C");
    assert_eq!(rows[4].label(), "U+202E");
    for row in rows {
        assert!(!row.label().contains('\u{1b}'));
        assert!(!row.state().explanation().is_empty());
    }
    assert_eq!(editor.summary().rejected, 4);
    assert!(!editor.can_apply());
    assert_eq!(
        editor.apply().unwrap_err(),
        ApplyError::Blocked {
            index: 1,
            state: RowState::Rejected(GlyphFailureReason::UnsupportedScalar),
        }
    );
}

#[test]
fn unavailable_multi_cell_and_invisible_states_are_explicit_without_substitution() {
    let mut sparse = editor(sparse_ascii_font());
    sparse.set_draft("AC");
    sparse
        .refresh(&budget(), &CancellationToken::new())
        .unwrap();
    assert_eq!(sparse.rows()[1].state(), RowState::Unavailable);
    assert!(sparse.rows()[1].mask().is_none());
    assert!(sparse.rows()[1].coverage().is_none());
    assert!(!sparse.can_apply());

    let mut wide = editor(complete_repertoire_font(Some('A')));
    wide.set_draft("AB");
    wide.refresh(&budget(), &CancellationToken::new()).unwrap();
    assert_eq!(wide.rows()[0].state(), RowState::MultiCell);
    assert_eq!(wide.rows()[1].state(), RowState::Ready);

    // An invisible glyph is flagged but does not stop the matcher from building its table.
    let mut dots = editor(complete_repertoire_font(None));
    dots.set_draft("\u{2800}\u{2801}");
    dots.refresh(&budget(), &CancellationToken::new()).unwrap();
    assert_eq!(dots.rows()[0].state(), RowState::Invisible);
    assert_eq!(dots.summary().invisible, 1);
    assert!(dots.can_apply());
}

#[test]
fn presets_load_and_failed_refresh_keeps_the_last_good_rows() {
    let mut editor = editor(complete_repertoire_font(None));
    editor
        .load_preset(GlyphRepertoirePreset::PrintableAscii)
        .unwrap();
    editor
        .refresh(&budget(), &CancellationToken::new())
        .unwrap();
    assert_eq!(editor.rows().len(), 95);
    assert!(editor.can_apply());
    assert_eq!(editor.apply().unwrap().characters().len(), 95);

    editor.set_draft("AB");
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        editor.refresh(&budget(), &cancelled).unwrap_err(),
        Error::Cancelled
    );
    assert!(editor.is_stale());
    assert_eq!(editor.rows().len(), 95, "previous report stays visible");
    assert_eq!(editor.apply().unwrap_err(), ApplyError::Stale);

    editor.set_draft(&"A".repeat(ascii_convert::MAX_INSPECTED_ENTRIES + 1));
    assert_eq!(
        editor
            .refresh(&budget(), &CancellationToken::new())
            .unwrap_err(),
        Error::BudgetExceeded(BudgetKind::WorkUnits)
    );
    editor.set_draft("");
    editor
        .refresh(&budget(), &CancellationToken::new())
        .unwrap();
    assert_eq!(editor.apply().unwrap_err(), ApplyError::Empty);
}

#[test]
fn changing_the_font_marks_the_report_stale() {
    let mut editor = editor(complete_repertoire_font(None));
    editor.set_draft("C");
    editor
        .refresh(&budget(), &CancellationToken::new())
        .unwrap();
    assert_eq!(editor.rows()[0].state(), RowState::Ready);
    editor.set_font(Arc::from(sparse_ascii_font()), geometry());
    assert!(editor.is_stale());
    editor
        .refresh(&budget(), &CancellationToken::new())
        .unwrap();
    assert_eq!(editor.rows()[0].state(), RowState::Unavailable);
}
