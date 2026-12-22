//! The built-in `builtin-mono` face: complete printable-ASCII coverage, deterministic tables,
//! honest refusal of scalars it does not draw, and the shared budget and cancellation rules.

use ascii_convert::{
    BUILTIN_MONO_DESIGN_VERSION, BUILTIN_MONO_FACE, GlyphConfig, GlyphRepertoire,
    GlyphRepertoirePreset, build_builtin_glyph_table, builtin_mono_covers,
};
use ascii_core::{Budget, BudgetKind, CancellationToken, Error, GlyphFailureReason};

fn config(width: u32, height: u32, baseline: u32) -> GlyphConfig {
    GlyphConfig::new(8.0, width, height, baseline).unwrap()
}

fn budget() -> Budget {
    Budget::new(1024, 64 * 1024 * 1024, 64 * 1024 * 1024)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The bake repertoire at the bake geometry. Pinned so any change to the design, the coverage
/// rule or the fingerprint is a visible, reviewed change (and a design-version bump).
const BAKE_TABLE_FINGERPRINT: &str =
    "d7881eb8aad939690678d8f9060a04cc8cfaa0075053513a05d9c047722833be";

#[test]
fn face_identity_is_stable() {
    assert_eq!(BUILTIN_MONO_FACE, "builtin-mono");
    assert_eq!(BUILTIN_MONO_DESIGN_VERSION, 1);
}

#[test]
fn printable_ascii_builds_a_complete_table() {
    let repertoire = GlyphRepertoire::from_preset(GlyphRepertoirePreset::PrintableAscii).unwrap();
    let table = build_builtin_glyph_table(
        &repertoire,
        &config(8, 12, 9),
        &budget(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(table.glyphs().len(), 95);
    assert_eq!((table.cell_width(), table.cell_height()), (8, 12));
    for glyph in table.glyphs() {
        assert!(builtin_mono_covers(glyph.character()));
        assert_eq!(glyph.mask().len(), 8 * 12);
        assert_eq!(glyph.metrics().advance(), 8.0);
        if glyph.character() == ' ' {
            assert_eq!(glyph.mean_coverage(), 0.0);
        } else {
            assert!(glyph.mean_coverage() > 0.0, "{:?}", glyph.character());
        }
    }
    // Table order is ascending coverage, as for parsed fonts.
    assert!(
        table
            .glyphs()
            .windows(2)
            .all(|pair| pair[0].mean_coverage() <= pair[1].mean_coverage())
    );
}

#[test]
fn bake_table_is_byte_identical_across_builds_and_pinned() {
    let repertoire = GlyphRepertoire::new(" .:-=+*#%@").unwrap();
    let build = || {
        build_builtin_glyph_table(
            &repertoire,
            &config(8, 12, 9),
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap()
    };
    let (first, second) = (build(), build());
    assert_eq!(first, second);
    assert_eq!(hex(first.fingerprint()), BAKE_TABLE_FINGERPRINT);
    let order: String = first.glyphs().iter().map(|g| g.character()).collect();
    assert_eq!(order.chars().next(), Some(' '));
    assert_eq!(order.chars().last(), Some('@'), "order {order:?}");
    let darkest = first.glyphs().last().unwrap().mean_coverage();
    assert!(
        darkest > 0.25,
        "the densest glyph inks a quarter of the cell"
    );
}

#[test]
fn fingerprint_names_repertoire_and_geometry() {
    let token = CancellationToken::new();
    let table = |text: &str, config: GlyphConfig| {
        let repertoire = GlyphRepertoire::new(text).unwrap();
        *build_builtin_glyph_table(&repertoire, &config, &budget(), &token)
            .unwrap()
            .fingerprint()
    };
    let base = table(" .#@", config(8, 12, 9));
    // Input order does not matter: repertoires are canonical.
    assert_eq!(base, table("@#. ", config(8, 12, 9)));
    assert_ne!(base, table(" .#", config(8, 12, 9)));
    assert_ne!(base, table(" .#@", config(8, 16, 9)));
    assert_ne!(base, table(" .#@", config(10, 12, 9)));
    assert_ne!(base, table(" .#@", config(8, 12, 10)));
}

#[test]
fn any_cell_size_keeps_ink_inside_the_cell() {
    let repertoire = GlyphRepertoire::new("#@W").unwrap();
    for (width, height) in [(1, 1), (5, 7), (7, 10), (8, 16), (13, 29), (64, 96)] {
        let table = build_builtin_glyph_table(
            &repertoire,
            &config(width, height, height),
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap();
        for glyph in table.glyphs() {
            assert_eq!(glyph.mask().len(), (width * height) as usize);
            assert!(glyph.mean_coverage() > 0.0 && glyph.mean_coverage() < 1.0);
        }
    }
}

#[test]
fn scalars_outside_the_face_are_unavailable_not_substituted() {
    for text in [" .\u{2588}", "\u{2800}", " .:\u{259f}"] {
        let repertoire = GlyphRepertoire::new(text).unwrap();
        let error = build_builtin_glyph_table(
            &repertoire,
            &config(8, 12, 9),
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap_err();
        assert!(
            matches!(
                error,
                Error::Glyph {
                    reason: GlyphFailureReason::GlyphUnavailable,
                    ..
                }
            ),
            "{text:?}: {error:?}"
        );
    }
}

#[test]
fn budget_and_cancellation_are_enforced() {
    let repertoire = GlyphRepertoire::from_preset(GlyphRepertoirePreset::PrintableAscii).unwrap();
    let small = Budget::new(1024, 1024, 64 * 1024 * 1024);
    assert_eq!(
        build_builtin_glyph_table(
            &repertoire,
            &config(8, 12, 9),
            &small,
            &CancellationToken::new()
        )
        .unwrap_err(),
        Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
    let no_work = Budget::new(1024, 64 * 1024 * 1024, 16);
    assert_eq!(
        build_builtin_glyph_table(
            &repertoire,
            &config(8, 12, 9),
            &no_work,
            &CancellationToken::new()
        )
        .unwrap_err(),
        Error::BudgetExceeded(BudgetKind::WorkUnits)
    );
    let huge = GlyphConfig::new(8.0, 4096, 4096, 9).unwrap();
    assert_eq!(
        build_builtin_glyph_table(&repertoire, &huge, &budget(), &CancellationToken::new())
            .unwrap_err(),
        Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        build_builtin_glyph_table(&repertoire, &config(8, 12, 9), &budget(), &cancelled)
            .unwrap_err(),
        Error::Cancelled
    );
}
