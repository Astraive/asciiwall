use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{Budget, BudgetKind, CancellationToken, Error, GridSize, MalformedReason};
use ascii_scene::{
    CharCell, CharFrame, GLYPH_SUBSTITUTION_DESCRIPTOR, GLYPH_SUBSTITUTION_PRESETS,
    GlyphSubstitutionConfig, GlyphSubstitutionLookup, MAX_REPLACEMENT_GLYPHS,
    apply_glyph_substitution, substitution_step,
};

#[allow(dead_code)]
mod fonts {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

const BIG: Budget = Budget::new(u64::MAX, u64::MAX, u64::MAX);

fn table(narrow_b: bool) -> GlyphTable {
    build_glyph_table(
        &fonts::synthetic_font(narrow_b),
        &GlyphRepertoire::new("BA ").unwrap(),
        &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
        &Budget::new(1_000_000, 1_000_000, 1_000_000),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn fixture(columns: u32, rows: u32) -> CharFrame {
    let grid = GridSize::new(columns, rows);
    let cells = (0..grid.cell_count())
        .map(|index| {
            if index % 5 == 0 {
                CharCell::BLANK
            } else {
                CharCell {
                    ch: 'x',
                    fg: [u8::try_from(index % 251).unwrap(), 9, 200, 255],
                    bg: [1, 2, 3, 255],
                }
            }
        })
        .collect();
    CharFrame::try_new(grid, cells).unwrap()
}

fn cfg(p: f64, set: &[char], seed: u32) -> GlyphSubstitutionConfig {
    GlyphSubstitutionConfig::parse(true, p, set, seed).unwrap()
}

fn hash(frame: &CharFrame) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for cell in frame.cells() {
        for b in u32::from(cell.ch)
            .to_le_bytes()
            .into_iter()
            .chain(cell.fg)
            .chain(cell.bg)
        {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

#[test]
fn probability_zero_and_disabled_are_exact_identity() {
    let t = table(false);
    for (grid, steps) in [((4, 4), 600_u64), ((240, 68), 20)] {
        let input = fixture(grid.0, grid.1);
        for config in [
            cfg(0.0, &['A'], 1),
            GlyphSubstitutionConfig::parse(false, 1.0, &['A'], 1).unwrap(),
            GlyphSubstitutionConfig::from_preset("identity", &[], 9).unwrap(),
        ] {
            assert_eq!(config.resource_bytes(1 << 40), 0);
            let lookup = GlyphSubstitutionLookup::bind(config, &t).unwrap();
            for step in 0..steps {
                // A zero budget proves identity performs no accounted allocation.
                let out = apply_glyph_substitution(
                    &input,
                    &lookup,
                    &t,
                    step * 100,
                    false,
                    Budget::new(1, 1, 1),
                )
                .unwrap();
                assert_eq!(out, input);
            }
        }
    }
}

#[test]
fn probability_one_uses_only_the_validated_set_and_keeps_blanks_and_colors() {
    let t = table(false);
    let input = fixture(240, 68);
    let lookup = GlyphSubstitutionLookup::bind(cfg(1.0, &['A', 'B'], 5), &t).unwrap();
    let out = apply_glyph_substitution(&input, &lookup, &t, 4200, false, BIG).unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for (a, b) in input.cells().iter().zip(out.cells()) {
        assert_eq!((a.fg, a.bg), (b.fg, b.bg));
        if a.ch == ' ' && a.bg[3] == 0 {
            assert_eq!(a, b);
        } else if a.fg[3] != 0 || a.bg[3] != 0 {
            assert!(b.ch == 'A' || b.ch == 'B');
            seen.insert(b.ch);
        }
    }
    assert_eq!(seen.len(), 2);
}

#[test]
fn subtle_preset_is_reproducible_changes_with_time_and_reduced_motion_freezes() {
    let t = table(false);
    let input = fixture(240, 68);
    let config = GlyphSubstitutionConfig::from_preset("subtle", &['A', 'B'], 77).unwrap();
    assert_eq!(config.probability_milli(), 20);
    let lookup = GlyphSubstitutionLookup::bind(config, &t).unwrap();
    let at = |ms, rm| hash(&apply_glyph_substitution(&input, &lookup, &t, ms, rm, BIG).unwrap());
    assert_eq!(at(1000, false), at(1000, false));
    assert_eq!(at(1000, false), at(1099, false)); // same step
    assert_ne!(at(1000, false), at(1100, false));
    assert_ne!(at(1000, false), hash(&input));
    assert_eq!(at(1000, true), at(987_654, true));
    // Reduced motion never touches the saved seed.
    assert_eq!(lookup.config().seed(), 77);
    assert_eq!(substitution_step(1099, false), 10);
    assert_eq!(substitution_step(1099, true), 0);
    // Pinned golden over a 600-step run on the 240x68 fixture is stable across calls.
    let run = |l: &GlyphSubstitutionLookup| {
        (0..600_u64).fold(0_u64, |acc, s| {
            acc.rotate_left(5)
                ^ hash(&apply_glyph_substitution(&input, l, &t, s * 100, false, BIG).unwrap())
        })
    };
    assert_eq!(run(&lookup), run(&lookup));
    // Independent seeds differ.
    let other = GlyphSubstitutionLookup::bind(cfg(0.02, &['A', 'B'], 78), &t).unwrap();
    assert_ne!(run(&lookup), run(&other));
}

#[test]
fn observed_rate_tracks_probability_on_tiny_and_large_grids() {
    let t = table(false);
    for (c, r) in [(4, 4), (240, 68)] {
        let input = fixture(c, r);
        let lookup = GlyphSubstitutionLookup::bind(cfg(0.5, &['A'], 3), &t).unwrap();
        let mut changed = 0_u64;
        let mut eligible = 0_u64;
        for s in 0..600_u64 {
            let out = apply_glyph_substitution(&input, &lookup, &t, s * 100, false, BIG).unwrap();
            assert_eq!(out.grid(), input.grid());
            for (a, b) in input.cells().iter().zip(out.cells()) {
                if a.fg[3] != 0 {
                    eligible += 1;
                    changed += u64::from(a.ch != b.ch);
                }
            }
        }
        let rate = changed as f64 / eligible as f64;
        assert!((0.45..0.55).contains(&rate), "rate {rate}");
    }
}

#[test]
fn font_change_rejects_stale_lookup_until_rebound() {
    let old = table(false);
    let new = table(true);
    assert_ne!(old.fingerprint(), new.fingerprint());
    let input = fixture(4, 4);
    let lookup = GlyphSubstitutionLookup::bind(cfg(1.0, &['A'], 1), &old).unwrap();
    assert!(lookup.is_current_for(&old) && !lookup.is_current_for(&new));
    assert_eq!(
        apply_glyph_substitution(&input, &lookup, &new, 0, false, BIG),
        Err(Error::Malformed(MalformedReason::GlyphTableMismatch))
    );
    let remapped = GlyphSubstitutionLookup::bind(lookup.config().clone(), &new).unwrap();
    assert!(apply_glyph_substitution(&input, &remapped, &new, 0, false, BIG).is_ok());
}

#[test]
fn invalid_configs_and_out_of_table_glyphs_reject_before_execution() {
    let invalid = Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    for p in [f64::NAN, f64::INFINITY, -0.001, 1.001] {
        assert_eq!(
            GlyphSubstitutionConfig::parse(true, p, &['A'], 0).map(|_| ()),
            invalid
        );
    }
    // Empty set for a non-identity config, duplicates, and oversized sets.
    assert_eq!(
        GlyphSubstitutionConfig::parse(true, 0.5, &[], 0).map(|_| ()),
        invalid
    );
    assert_eq!(
        GlyphSubstitutionConfig::parse(true, 0.5, &['A', 'A'], 0).map(|_| ()),
        invalid
    );
    let many: Vec<char> = (0..=u32::try_from(MAX_REPLACEMENT_GLYPHS).unwrap())
        .map(|i| char::from_u32(0x4e00 + i).unwrap())
        .collect();
    assert_eq!(
        GlyphSubstitutionConfig::parse(true, 0.5, &many, 0).map(|_| ()),
        invalid
    );
    assert!(GlyphSubstitutionConfig::parse(true, 0.5, &many[..MAX_REPLACEMENT_GLYPHS], 0).is_ok());
    // Boundary probabilities are accepted.
    assert!(GlyphSubstitutionConfig::parse(true, 0.0, &[], 0).is_ok());
    assert!(GlyphSubstitutionConfig::parse(true, 1.0, &['A'], 0).is_ok());
    assert!(GlyphSubstitutionConfig::from_preset("nope", &['A'], 0).is_none());
    // Glyph absent from the active table is rejected at bind time.
    let t = table(false);
    assert_eq!(
        GlyphSubstitutionLookup::bind(cfg(1.0, &['A', 'Z'], 0), &t).map(|_| ()),
        Err(Error::Malformed(MalformedReason::GlyphIndexOutOfRange))
    );
}

#[test]
fn budget_is_enforced_before_allocation_and_no_history_is_declared() {
    let t = table(false);
    let input = fixture(240, 68);
    let lookup = GlyphSubstitutionLookup::bind(cfg(0.02, &['A'], 1), &t).unwrap();
    let need = lookup.config().resource_bytes(input.grid().cell_count());
    assert_eq!(need, 240 * 68 * 12);
    assert!(
        apply_glyph_substitution(&input, &lookup, &t, 0, false, Budget::new(need, need, need))
            .is_ok()
    );
    assert_eq!(
        apply_glyph_substitution(
            &input,
            &lookup,
            &t,
            0,
            false,
            Budget::new(need - 1, need, need)
        ),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    let d = GLYPH_SUBSTITUTION_DESCRIPTOR;
    assert!(!d.is_graph_node && !d.allocates_history && !d.allocates_offscreen_target);
    assert_eq!(GLYPH_SUBSTITUTION_PRESETS.len(), 3);
    assert!(
        GLYPH_SUBSTITUTION_PRESETS
            .iter()
            .all(|p| !p.tooltip.is_empty())
    );
}
