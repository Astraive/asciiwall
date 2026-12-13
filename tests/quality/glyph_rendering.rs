//! QA-103: scenario evidence for glyph and rendering edge cases EC-011 through EC-015.
//!
//! Every fixture is generated from source constants (`support::*`) or written to a unique
//! temporary directory by the test; no third-party fonts are used. Each scenario prints one
//! `QA-103 receipt` line carrying the SHA-256 of the exact fixture bytes and the observed
//! outcome, so a run can be turned into an evidence record with `scripts/evidence.py`.
//! Run: `cargo test -p ascii-convert --test glyph_rendering -- --nocapture`.

#[path = "../../crates/ascii-convert/tests/support/mod.rs"]
mod support;

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use ascii_config::{GlyphRepertoireError, normalize_custom_glyphs};
use ascii_convert::{
    FontChangeMode, GlyphConfig, GlyphPreviewStatus, GlyphRepertoire, build_glyph_preview,
    build_glyph_table, plan_font_change,
};
use ascii_core::{Budget, CancellationToken, Error, GlyphFailureReason};
use sha2::{Digest, Sha256};
use support::repertoire_font::{complete_repertoire_font, sparse_ascii_font};
use support::synthetic_font::synthetic_font;

fn budget() -> Budget {
    Budget::new(1024, 128 * 1024 * 1024, 200_000_000)
}

fn config() -> GlyphConfig {
    GlyphConfig::new(8.0, 8, 12, 9).expect("supported raster geometry")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
        out
    })
}

fn sha256(parts: &[&[u8]]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part);
    }
    hex(&digest.finalize())
}

fn receipt(ec: &str, fixture_hash: &str, outcome: &str) {
    println!("QA-103 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

/// EC-011 (P1): a glyph absent from the selected font is reported explicitly and never filled
/// from `.notdef`, another glyph, or stale atlas memory.
#[test]
fn ec_011_missing_glyph_is_explicit_never_arbitrary_atlas_memory() {
    let font = sparse_ascii_font();
    let token = CancellationToken::new();

    // Reject path: a table is never published with a substituted mask.
    let repertoire = GlyphRepertoire::new("ABC").expect("supported repertoire");
    assert_eq!(
        build_glyph_table(&font, &repertoire, &config(), &budget(), &token),
        Err(Error::Glyph {
            character: 'C',
            reason: GlyphFailureReason::GlyphUnavailable,
        })
    );
    // The font's glyph 0 (`.notdef`) is a large solid rectangle; it must not leak into a mask.
    let covered = GlyphRepertoire::new("AB").expect("supported repertoire");
    let table = build_glyph_table(&font, &covered, &config(), &budget(), &token)
        .expect("covered glyphs build");
    assert_eq!(table.glyphs().len(), 2);
    assert!(table.glyphs().iter().all(|glyph| glyph.character() != 'C'));

    // Explicit state path: the preview carries no mask, coverage or metrics for the gap.
    let preview = build_glyph_preview(&font, 'C', &config(), &budget(), &token)
        .expect("missing glyph is an explicit state");
    assert_eq!(preview.status(), GlyphPreviewStatus::Unavailable);
    assert!(preview.mask().is_none());
    assert!(preview.mean_coverage().is_none());
    assert!(preview.metrics().is_none());
    // A glyph that exists is unaffected, so the state is specific to the missing scalar.
    let present = build_glyph_preview(&font, 'A', &config(), &budget(), &token)
        .expect("present glyph previews");
    assert_eq!(present.status(), GlyphPreviewStatus::Available);

    receipt(
        "EC-011",
        &sha256(&[&font, b"ABC"]),
        "table-rejected-GlyphUnavailable;preview-Unavailable-no-mask",
    );
}

/// EC-012 (P0): control and bidi characters in a custom charset are rejected, at the settings
/// layer and again at the engine boundary, naming the offending scalar.
#[test]
fn ec_012_control_and_bidi_charset_entries_are_rejected() {
    let offenders = [
        '\u{0000}', '\u{0009}', '\u{000a}', '\u{001b}', '\u{007f}', '\u{0085}', '\u{061c}',
        '\u{200e}', '\u{200f}', '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}',
    ];
    let mut listing = String::new();
    for offender in offenders {
        let input = format!("AB{offender}C");
        assert_eq!(
            normalize_custom_glyphs(&input),
            Err(GlyphRepertoireError::UnsupportedCharacter),
            "settings layer must reject U+{:04X}",
            offender as u32
        );
        assert_eq!(
            GlyphRepertoire::new(&input),
            Err(Error::Glyph {
                character: offender,
                reason: GlyphFailureReason::UnsupportedScalar,
            }),
            "engine must reject U+{:04X}",
            offender as u32
        );
        write!(listing, "U+{:04X},", offender as u32).expect("string write");
    }
    // Nothing partial is accepted: the supported neighbours alone still normalize.
    assert_eq!(normalize_custom_glyphs("ABC").as_deref(), Ok("ABC"));

    receipt(
        "EC-012",
        &sha256(&[listing.as_bytes()]),
        "all-control-and-bidi-entries-rejected-at-config-and-engine",
    );
}

/// EC-013 (P1): combining marks, variation selectors, ZWJ emoji sequences, emoji and wide
/// scalars are outside the v1 single-cell repertoire and are rejected with a typed error.
#[test]
fn ec_013_combining_emoji_and_multicell_sequences_are_rejected() {
    let sequences = [
        "e\u{0301}",                  // combining acute accent
        "\u{0301}",                   // lone combining mark
        "\u{2764}\u{fe0f}",           // heart + emoji variation selector
        "\u{1f468}\u{200d}\u{1f469}", // emoji ZWJ sequence
        "\u{1f600}",                  // emoji
        "\u{4e00}",                   // wide CJK ideograph
        "\u{ff21}",                   // fullwidth Latin letter
    ];
    let mut listing = String::new();
    for sequence in sequences {
        assert_eq!(
            normalize_custom_glyphs(sequence),
            Err(GlyphRepertoireError::UnsupportedCharacter),
            "settings layer must reject {sequence:?}"
        );
        assert!(
            matches!(
                GlyphRepertoire::new(sequence),
                Err(Error::Glyph {
                    reason: GlyphFailureReason::UnsupportedScalar,
                    ..
                })
            ),
            "engine must reject {sequence:?}"
        );
        listing.push_str(sequence);
        listing.push('\n');
    }

    // A supported scalar that the selected font renders wider than one cell is classified
    // multi-cell with no mask, not squeezed or clipped into a single cell.
    let wide_font = complete_repertoire_font(Some('A'));
    let preview = build_glyph_preview(
        &wide_font,
        'A',
        &config(),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("multi-cell glyph is an explicit preview state");
    assert_eq!(preview.status(), GlyphPreviewStatus::MultiCell);
    assert!(preview.mask().is_none());

    receipt(
        "EC-013",
        &sha256(&[listing.as_bytes(), &wide_font]),
        "unsupported-v1-repertoire-rejected-typed-error;wide-glyph-MultiCell-no-mask",
    );
}

/// EC-014 (P1): duplicate entries are normalized at the settings layer (first occurrence
/// kept); the engine canonicalizes order, and identical-coverage glyphs keep a stable,
/// scalar-ordered position independent of input order.
#[test]
fn ec_014_duplicates_normalize_and_identical_coverage_has_stable_order() {
    assert_eq!(normalize_custom_glyphs("AABA B").as_deref(), Ok("AB "));
    assert_eq!(normalize_custom_glyphs("BAAB").as_deref(), Ok("BA"));
    // The engine boundary refuses an un-normalized repertoire rather than silently guessing.
    assert_eq!(
        GlyphRepertoire::new("AAB"),
        Err(Error::Glyph {
            character: 'A',
            reason: GlyphFailureReason::DuplicateScalar,
        })
    );

    // In the synthetic font `A` and `B` have identical outlines, hence identical coverage.
    let font = synthetic_font(false);
    let token = CancellationToken::new();
    let build = |input: &str| {
        let normalized = normalize_custom_glyphs(input).expect("normalizes");
        let repertoire = GlyphRepertoire::new(&normalized).expect("canonical repertoire");
        build_glyph_table(&font, &repertoire, &config(), &budget(), &token).expect("table builds")
    };
    let forward = build("AB ");
    let reversed = build("B  AAB");
    let order = |table: &ascii_convert::GlyphTable| {
        table
            .glyphs()
            .iter()
            .map(|glyph| glyph.character())
            .collect::<String>()
    };
    assert_eq!(forward.fingerprint(), reversed.fingerprint());
    assert_eq!(order(&forward), order(&reversed));
    let a = forward
        .glyphs()
        .iter()
        .find(|g| g.character() == 'A')
        .expect("A");
    let b = forward
        .glyphs()
        .iter()
        .find(|g| g.character() == 'B')
        .expect("B");
    assert_eq!(
        a.mean_coverage(),
        b.mean_coverage(),
        "fixture has identical coverage"
    );
    assert_eq!(a.mask(), b.mask());
    let position = |c: char| order(&forward).find(c).expect("present");
    assert!(position('A') < position('B'), "ties break by scalar order");
    // Repeated builds are bit-identical.
    assert_eq!(build("AB ").fingerprint(), forward.fingerprint());

    receipt(
        "EC-014",
        &sha256(&[&font, b"AABA B|B  AAB"]),
        "duplicates-normalized-first-occurrence;identical-coverage-A-before-B-fingerprint-stable",
    );
}

/// EC-015 (P1): replacing the font file's bytes at the same path changes the table
/// fingerprint, and the font-change plan invalidates glyph-dependent caches; an unchanged
/// file keeps them.
#[test]
fn ec_015_font_changed_at_same_path_invalidates_fingerprint_and_caches() {
    let directory: PathBuf = std::env::temp_dir().join(format!(
        "asciiwall-qa103-ec015-{}-{}",
        std::process::id(),
        sha256(&[format!("{:?}", std::time::SystemTime::now()).as_bytes()])
    ));
    fs::create_dir_all(&directory).expect("create unique temp directory");
    let path = directory.join("selected-font.ttf");
    let token = CancellationToken::new();
    let repertoire = GlyphRepertoire::new("AB ").expect("repertoire");
    let load = |path: &PathBuf| {
        let bytes = fs::read(path).expect("read font from path");
        let table = build_glyph_table(&bytes, &repertoire, &config(), &budget(), &token)
            .expect("table builds");
        (sha256(&[&bytes]), *table.fingerprint())
    };

    let original = synthetic_font(false);
    let replacement = synthetic_font(true);
    fs::write(&path, &original).expect("write original font");
    let (original_hash, before) = load(&path);
    let (_, reread) = load(&path);
    let unchanged = plan_font_change(&before, &reread, FontChangeMode::Equivalent);
    assert!(!unchanged.invalidate_matching_cache && !unchanged.invalidate_grid_cache);

    fs::write(&path, &replacement).expect("replace font at the same path");
    let (replacement_hash, after) = load(&path);
    assert_ne!(original_hash, replacement_hash);
    assert_ne!(
        before, after,
        "same path, new bytes must change the fingerprint"
    );
    let plan = plan_font_change(&before, &after, FontChangeMode::Equivalent);
    assert!(plan.invalidate_matching_cache && plan.invalidate_grid_cache && plan.recompute_grid);
    let stylistic = plan_font_change(&before, &after, FontChangeMode::StylisticReuse);
    assert!(
        stylistic.invalidate_matching_cache,
        "matching cache is never reused"
    );
    assert!(!stylistic.claims_equivalence);

    fs::remove_dir_all(&directory).expect("remove temp directory");
    receipt(
        "EC-015",
        &sha256(&[&original, &replacement]),
        "same-path-new-bytes-fingerprint-changed;matching-and-grid-caches-invalidated",
    );
}
