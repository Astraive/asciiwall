//! QA-104 EC-016: corrupt or oversized font input. The restricted parser must reject every case
//! with a typed error under budget and never publish a glyph table or panic. The fixtures are
//! synthetic and rights-cleared (derived from the repository's pinned synthetic font); this is
//! automated component evidence, not the native-manual EC-016 receipt.
#[path = "../../ascii-convert/tests/support/synthetic_font.rs"]
#[allow(dead_code)]
mod synthetic_font;

use ascii_convert::{GlyphConfig, GlyphRepertoire, build_glyph_table};
use ascii_core::{Budget, BudgetKind, CancellationToken, Error};
use sha2::{Digest, Sha256};

const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;

fn build(font: &[u8]) -> Result<(), Error> {
    let config = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    let budget = Budget::new(32 * 1024 * 1024, 32 * 1024 * 1024, 20_000_000);
    build_glyph_table(
        font,
        &repertoire,
        &config,
        &budget,
        &CancellationToken::new(),
    )
    .map(|_| ())
}

#[test]
fn ec016_corrupt_font_inputs_are_rejected_without_panic_or_table() {
    let valid = synthetic_font::synthetic_font(false);
    assert_eq!(build(&valid), Ok(()), "control: the pinned fixture parses");
    println!("ec016 valid_font_sha256={:x}", Sha256::digest(&valid));

    let mut cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("garbage", vec![0xA5; 4096]),
        ("zeros", vec![0; 4096]),
        ("magic-only", valid[..4].to_vec()),
        ("truncated-directory", valid[..12.min(valid.len())].to_vec()),
        ("truncated-half", valid[..valid.len() / 2].to_vec()),
        ("truncated-last-byte", valid[..valid.len() - 1].to_vec()),
    ];
    // Corrupt the table directory: every table offset/length field set to an out-of-range value.
    let mut bad_directory = valid.clone();
    for byte in bad_directory.iter_mut().skip(12).take(16 * 8) {
        *byte = 0xFF;
    }
    cases.push(("directory-out-of-range", bad_directory));
    // Single-byte flips across the header and table area must never panic.
    for index in (0..valid.len().min(512)).step_by(7) {
        let mut flipped = valid.clone();
        flipped[index] ^= 0xFF;
        cases.push(("bit-flip", flipped));
    }

    let mut rejected = 0;
    for (name, font) in &cases {
        // A flipped byte may leave a still-valid font; the contract is typed result, no panic.
        match build(font) {
            Ok(()) => assert!(*name == "bit-flip", "{name} unexpectedly parsed"),
            Err(error) => {
                rejected += 1;
                assert!(
                    !matches!(error, Error::Cancelled | Error::PermissionDenied),
                    "{name}: unexpected error class {error:?}"
                );
            }
        }
    }
    assert!(rejected >= 8, "structural corruption must be rejected");
}

#[test]
fn ec016_oversized_font_is_rejected_at_the_byte_budget_before_parsing() {
    let boundary = vec![0; MAX_FONT_BYTES];
    assert_ne!(
        build(&boundary),
        Err(Error::BudgetExceeded(BudgetKind::EncodedBytes)),
        "exactly at the ceiling is judged by the parser, not the byte budget"
    );
    let oversized = vec![0; MAX_FONT_BYTES + 1];
    assert_eq!(
        build(&oversized),
        Err(Error::BudgetExceeded(BudgetKind::EncodedBytes))
    );
    assert_eq!(
        build(&vec![0; MAX_FONT_BYTES * 2]),
        Err(Error::BudgetExceeded(BudgetKind::EncodedBytes))
    );
}

#[test]
fn ec016_parser_allocations_are_bounded_by_the_caller_budget() {
    let font = synthetic_font::synthetic_font(false);
    let config = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    let token = CancellationToken::new();
    for work in [0_u64, 1, 16] {
        let tiny = Budget::new(1024, 32 * 1024 * 1024, work);
        let result = build_glyph_table(&font, &repertoire, &config, &tiny, &token);
        assert!(
            matches!(result, Err(Error::BudgetExceeded(_))),
            "work budget {work} must reject before publishing a table, got {:?}",
            result.map(|_| ())
        );
    }
}
