mod support;

use ascii_convert::{
    Budget, CancellationToken, GlyphConfig, GlyphPreview, GlyphRecord, GlyphRejection,
    GlyphRejectionReason, GlyphTable, GlyphTableError, build_glyph_table,
    is_supported_single_cell_glyph, validate_supported_single_cell_glyph,
};
use sha2::{Digest, Sha256};
use support::synthetic_font::{repertoire_font, synthetic_font, variable_width_font};

fn config(raster_size: f32) -> GlyphConfig {
    let raster_pixels = raster_size as u32;
    let cell_width = raster_pixels * 5 / 8;
    let cell_height = raster_pixels * 7 / 8;
    GlyphConfig::new(raster_size, cell_width, cell_height, cell_height)
        .expect("fixture geometry is valid")
}

fn budget() -> Budget {
    Budget::new(64 * 1024 * 1024, 64 * 1024 * 1024, 500_000_000)
}

fn build(
    font: &[u8],
    charset: &str,
    raster_size: f32,
) -> Result<GlyphTable, GlyphTableError> {
    build_glyph_table(
        font,
        charset,
        &config(raster_size),
        &budget(),
        &CancellationToken::new(),
    )
}

fn supported_repertoire() -> String {
    let mut repertoire = String::with_capacity(383);
    for scalar in (0x20..=0x7e).chain(0x2580..=0x259f).chain(0x2800..=0x28ff) {
        repertoire.push(char::from_u32(scalar).expect("curated repertoire scalar is valid"));
    }
    repertoire
}

fn record(table: &GlyphTable, character: char) -> &GlyphRecord {
    table
        .glyphs()
        .iter()
        .find(|glyph| glyph.character() == character)
        .expect("complete repertoire fixture contains every requested glyph")
}

fn reject(result: Result<GlyphTable, GlyphTableError>) -> GlyphRejection {
    match result {
        Err(GlyphTableError::RejectedGlyph(rejection)) => rejection,
        other => panic!("expected a glyph-specific rejection, got {other:?}"),
    }
}

fn digest_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut result = String::with_capacity(digest.len() * 2);
    for byte in digest {
        result.push(char::from(HEX[usize::from(byte >> 4)]));
        result.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    result
}

fn emit_repertoire_evidence(font: &[u8]) {
    println!(
        "FNT-002 command=`cargo test -p ascii-convert --test repertoire -- --nocapture`; target={}-{}; font_fixture_sha256={}; fontdue=0.9.3",
        std::env::consts::OS,
        std::env::consts::ARCH,
        digest_hex(font)
    );
    for raster_size in [8.0, 16.0] {
        let glyph_config = config(raster_size);
        let mut bytes = Vec::with_capacity(16);
        bytes.extend_from_slice(&glyph_config.raster_size().to_bits().to_le_bytes());
        bytes.extend_from_slice(&glyph_config.cell_width().to_le_bytes());
        bytes.extend_from_slice(&glyph_config.cell_height().to_le_bytes());
        bytes.extend_from_slice(&glyph_config.baseline().to_le_bytes());
        println!(
            "FNT-002 raster_size={raster_size}; cell={}x{}; baseline={}; config_sha256={}",
            glyph_config.cell_width(),
            glyph_config.cell_height(),
            glyph_config.baseline(),
            digest_hex(&bytes)
        );
    }
}

#[test]
fn public_predicate_and_rejections_define_the_curated_policy() {
    for scalar in (0x20..=0x7e).chain(0x2580..=0x259f).chain(0x2800..=0x28ff) {
        let character = char::from_u32(scalar).expect("curated scalar is valid");
        assert!(is_supported_single_cell_glyph(character));
        assert_eq!(validate_supported_single_cell_glyph(character), Ok(()));
    }

    for character in ['\0', '\n', '\u{1b}', '\u{7f}', '\u{80}'] {
        assert!(!is_supported_single_cell_glyph(character));
        let rejection = validate_supported_single_cell_glyph(character)
            .expect_err("control scalar is rejected");
        assert_eq!(rejection.character(), character);
        assert_eq!(rejection.reason(), GlyphRejectionReason::ControlCharacter);
    }

    for character in ['\u{061c}', '\u{202e}', '\u{2066}', '\u{2069}'] {
        let rejection = validate_supported_single_cell_glyph(character)
            .expect_err("bidirectional control is rejected");
        assert_eq!(rejection.character(), character);
        assert_eq!(rejection.reason(), GlyphRejectionReason::BidirectionalControl);
    }

    for character in ['\u{0301}', '\u{fe0f}', '\u{200d}'] {
        let rejection = validate_supported_single_cell_glyph(character)
            .expect_err("combining sequence scalar is rejected");
        assert_eq!(rejection.character(), character);
        assert_eq!(rejection.reason(), GlyphRejectionReason::CombiningSequence);
    }

    for character in ['\u{4e00}', '\u{1f600}', '\u{00a0}'] {
        let rejection = validate_supported_single_cell_glyph(character)
            .expect_err("unverified-width scalar is rejected");
        assert_eq!(rejection.character(), character);
        assert_eq!(rejection.reason(), GlyphRejectionReason::OutsideSupportedRepertoire);
    }
}

#[test]
fn builder_reports_the_offending_control_bidi_combining_and_unsupported_scalar() {
    let font = synthetic_font(false);
    for (character, reason) in [
        ('\n', GlyphRejectionReason::ControlCharacter),
        ('\u{202e}', GlyphRejectionReason::BidirectionalControl),
        ('\u{0301}', GlyphRejectionReason::CombiningSequence),
        ('\u{1f600}', GlyphRejectionReason::OutsideSupportedRepertoire),
        ('\u{4e00}', GlyphRejectionReason::OutsideSupportedRepertoire),
    ] {
        let rejection = reject(build(&font, &character.to_string(), 8.0));
        assert_eq!(rejection.character(), character);
        assert_eq!(rejection.reason(), reason);
    }
    let sequence = reject(build(&font, "A\u{0301}", 8.0));
    assert_eq!(sequence.character(), '\u{0301}');
    assert_eq!(sequence.reason(), GlyphRejectionReason::CombiningSequence);
    let mixed = reject(build(&font, "\u{4e00}\u{202e}", 8.0));
    let reversed = reject(build(&font, "\u{202e}\u{4e00}", 8.0));
    assert_eq!(mixed, reversed);
}


#[test]
fn builder_rejects_missing_and_variable_advance_glyphs_with_scalar_details() {
    let missing = reject(build(&synthetic_font(false), "C", 8.0));
    assert_eq!(missing.character(), 'C');
    assert_eq!(missing.reason(), GlyphRejectionReason::GlyphUnavailable);

    let variable = reject(build(&variable_width_font(), " A", 8.0));
    assert_eq!(variable.character(), 'A');
    assert_eq!(variable.reason(), GlyphRejectionReason::VariableAdvanceWidth);
}

#[test]
fn full_repertoire_is_canonical_measured_and_previewed_from_matching_masks() {
    let font = repertoire_font();
    emit_repertoire_evidence(&font);
    let repertoire = supported_repertoire();
    let reversed = repertoire.chars().rev().collect::<String>();
    let table = build(&font, &repertoire, 8.0).expect("complete synthetic repertoire builds");
    let reversed_table = build(&font, &reversed, 8.0)
        .expect("reversing requested repertoire preserves complete output");

    assert_eq!(table.fingerprint(), reversed_table.fingerprint());
    assert_eq!(table.cell_width(), 5);
    assert_eq!(table.cell_height(), 7);
    assert_eq!(table.glyphs().len(), 383);
    let mut actual_scalars = table
        .glyphs()
        .iter()
        .map(|glyph| glyph.character())
        .collect::<Vec<_>>();
    actual_scalars.sort_unstable();
    assert_eq!(actual_scalars, repertoire.chars().collect::<Vec<_>>());

    let space = record(&table, ' ');
    let space_preview: GlyphPreview<'_> = table.preview(' ').expect("space preview is retained");
    assert!(!space.is_visible());
    assert!(!space_preview.is_visible());
    assert!(space.mask().iter().all(|&coverage| coverage == 0));
    assert_eq!(space_preview.mask(), space.mask());
    assert!(core::ptr::eq(
        space_preview.mask().as_ptr(),
        space.mask().as_ptr()
    ));
    assert!(space.metrics().advance() > 0.0);
    assert_eq!(space_preview.mean_coverage(), space.mean_coverage());
    assert!(table.preview('\n').is_none());

    for scalar in 0x2580..=0x259f {
        let character = char::from_u32(scalar).expect("Block Element scalar is valid");
        assert!(record(&table, character).is_visible());
    }
    let upper = record(&table, '\u{2580}').centroid().expect("upper block has ink");
    let left = record(&table, '\u{258c}').centroid().expect("left block has ink");
    let right = record(&table, '\u{2590}').centroid().expect("right block has ink");
    let lower = record(&table, '\u{2584}').centroid().expect("lower block has ink");
    assert!(upper.y() < 3.5);
    assert!(lower.y() > 3.5);
    assert!(left.x() < 2.5);
    assert!(right.x() > 2.5);
    assert!(record(&table, '\u{2591}').mean_coverage()
        < record(&table, '\u{2592}').mean_coverage());
    assert!(record(&table, '\u{2592}').mean_coverage()
        < record(&table, '\u{2593}').mean_coverage());

    for pattern in 0..=u16::from(u8::MAX) {
        let character = char::from_u32(0x2800 + u32::from(pattern))
            .expect("Braille pattern scalar is valid");
        let glyph = record(&table, character);
        assert_eq!(glyph.is_visible(), pattern != 0);
        assert_eq!(
            glyph.mask().iter().any(|&coverage| coverage != 0),
            pattern != 0
        );
    }

    let previews = [8.0, 16.0];
    for raster_size in previews {
        let small_set = "\u{2800}\u{2801}\u{2803}\u{28ff}";
        let preview_table = build(&font, small_set, raster_size)
            .expect("empty, sparse, and dense masks rasterize at supported sizes");
        let single_dot = preview_table.preview('\u{2801}').expect("sparse preview exists");
        let dense = preview_table.preview('\u{28ff}').expect("dense preview exists");
        let blank = preview_table.preview('\u{2800}').expect("blank preview exists");
        assert!(single_dot.is_visible());
        assert!(dense.is_visible());
        assert!(!blank.is_visible());
        assert_eq!(
            single_dot.mask().len(),
            (single_dot.cell_width() * single_dot.cell_height()) as usize
        );
        assert_eq!(
            dense.mask().len(),
            (dense.cell_width() * dense.cell_height()) as usize
        );
    }

    let single_dot_table = build(
        &font,
        "\u{2801}\u{2802}\u{2804}\u{2808}\u{2810}\u{2820}\u{2840}\u{2880}",
        16.0,
    )
    .expect("all individual Braille dots rasterize");
    let mut row_centers = [0.0; 8];
    for bit in 0..8 {
        let character =
            char::from_u32(0x2800u32 + (1u32 << bit)).expect("dot pattern scalar is valid");
        let centroid = record(&single_dot_table, character)
            .centroid()
            .expect("single-dot mask is visible");
        row_centers[bit] = centroid.y();
        if matches!(bit, 0 | 1 | 2 | 6) {
            assert!(centroid.x() < 5.0);
        } else {
            assert!(centroid.x() > 5.0);
        }
    }
    assert!(row_centers[0] < row_centers[1]);
    assert!(row_centers[1] < row_centers[2]);
    assert!(row_centers[2] < row_centers[6]);
    assert!(row_centers[3] < row_centers[4]);
    assert!(row_centers[4] < row_centers[5]);
    assert!(row_centers[5] < row_centers[7]);
    for (left_bit, right_bit) in [(0, 3), (1, 4), (2, 5), (6, 7)] {
        assert!((row_centers[left_bit] - row_centers[right_bit]).abs() < 1.0);
    }
}
