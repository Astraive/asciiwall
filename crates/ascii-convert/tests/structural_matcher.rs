mod support;

use ascii_convert::{
    GlyphConfig, GlyphTable, MAX_STRUCTURAL_CANDIDATES, PatchDimensions, StructuralCandidate,
    StructuralDescriptor, StructuralIndex, StructuralOrientation, StructuralScratch,
    StructuralSettings, StructuralWeights, build_glyph_table,
};
use ascii_core::{Budget, BudgetKind, CancellationToken, Error, MalformedReason};
use support::synthetic_font::{synthetic_font, synthetic_orientation_font};

const CELL_WIDTH: u32 = 8;
const CELL_HEIGHT: u32 = 12;

fn budget() -> Budget {
    Budget::new(8_000_000, 64_000_000, 16_000_000)
}

fn table(narrow_b: bool) -> GlyphTable {
    build_glyph_table(
        &synthetic_font(narrow_b),
        "AB ",
        &GlyphConfig::new(8.0, CELL_WIDTH, CELL_HEIGHT, 9).expect("fixture geometry is valid"),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("synthetic fixture font builds a measured glyph table")
}
fn orientation_table() -> GlyphTable {
    build_glyph_table(
        &synthetic_orientation_font(),
        " HV/\\",
        &GlyphConfig::new(8.0, CELL_WIDTH, CELL_HEIGHT, 9)
            .expect("orientation fixture geometry is valid"),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("rights-cleared orientation fixture builds a measured glyph table")
}

fn settings(
    width: u32,
    height: u32,
    max_candidates: usize,
    weights: StructuralWeights,
) -> StructuralSettings {
    StructuralSettings::new(
        PatchDimensions::new(width, height).expect("fixture patch dimensions are valid"),
        max_candidates,
        weights,
    )
    .expect("fixture structural settings are valid")
}

fn describe(patch: &[f32], width: u32, height: u32) -> StructuralDescriptor {
    StructuralDescriptor::from_luminance(
        patch,
        PatchDimensions::new(width, height).expect("fixture patch dimensions are valid"),
        (CELL_WIDTH, CELL_HEIGHT),
        1.0,
        0.0,
        &budget(),
        &CancellationToken::new(),
    )
    .expect("valid synthetic patch is described")
}

fn glyph_slot(table: &GlyphTable, character: char) -> u32 {
    u32::try_from(
        table
            .glyphs()
            .iter()
            .position(|glyph| glyph.character() == character)
            .expect("fixture repertoire contains the requested character"),
    )
    .expect("fixture table index fits in u32")
}

fn mask_luminance(mask: &[u8]) -> Vec<f32> {
    mask.iter()
        .map(|coverage| f32::from(*coverage) / 255.0)
        .collect()
}

fn nearest_upscale_2x(patch: &[f32], width: usize, height: usize) -> Vec<f32> {
    let scaled_width = width * 2;
    let mut scaled = vec![0.0; patch.len() * 4];
    for y in 0..height {
        for x in 0..width {
            let value = patch[y * width + x];
            for dy in 0..2 {
                for dx in 0..2 {
                    scaled[(y * 2 + dy) * scaled_width + x * 2 + dx] = value;
                }
            }
        }
    }
    scaled
}

#[test]
fn zero_gradient_and_directional_patches_have_finite_normalized_features() {
    let dimensions =
        PatchDimensions::new(CELL_WIDTH, CELL_HEIGHT).expect("fixture patch dimensions are valid");
    let constant_ink = vec![1.0_f32; dimensions.sample_count() as usize];
    let constant = describe(&constant_ink, CELL_WIDTH, CELL_HEIGHT);
    assert!(constant.mean_gradient() > 0.0);
    assert_ne!(
        constant.edge_orientation(),
        StructuralOrientation::default()
    );
    let mut horizontal_line = vec![0.0_f32; dimensions.sample_count() as usize];
    for y in 4..8 {
        for x in 1..7 {
            horizontal_line[(y * CELL_WIDTH + x) as usize] = 1.0;
        }
    }
    let horizontal = describe(&horizontal_line, CELL_WIDTH, CELL_HEIGHT);

    let mut vertical_line = vec![0.0_f32; dimensions.sample_count() as usize];
    for y in 1..11 {
        for x in 3..5 {
            vertical_line[(y * CELL_WIDTH + x) as usize] = 1.0;
        }
    }
    let vertical = describe(&vertical_line, CELL_WIDTH, CELL_HEIGHT);

    let mut positive_diagonal_line = vec![0.0_f32; dimensions.sample_count() as usize];
    for x in 1..7 {
        let y = x + 2;
        positive_diagonal_line[(y * CELL_WIDTH + x) as usize] = 1.0;
    }
    let positive_diagonal = describe(&positive_diagonal_line, CELL_WIDTH, CELL_HEIGHT);

    let mut negative_diagonal_line = vec![0.0_f32; dimensions.sample_count() as usize];
    for x in 1..7 {
        let y = 10 - x;
        negative_diagonal_line[(y * CELL_WIDTH + x) as usize] = 1.0;
    }
    let negative_diagonal = describe(&negative_diagonal_line, CELL_WIDTH, CELL_HEIGHT);

    assert!(horizontal.mean_gradient().is_finite());
    assert!(vertical.mean_gradient().is_finite());

    assert!(positive_diagonal.mean_gradient().is_finite());
    assert!(negative_diagonal.mean_gradient().is_finite());
    assert!((0.0..=1.0).contains(&horizontal.mean_coverage()));
    assert!((0.0..=1.0).contains(&vertical.mean_coverage()));
    assert!(horizontal.edge_orientation().horizontal() > horizontal.edge_orientation().vertical());
    assert!(vertical.edge_orientation().vertical() > vertical.edge_orientation().horizontal());

    assert!(
        positive_diagonal.edge_orientation().diagonal_positive()
            > positive_diagonal.edge_orientation().diagonal_negative()
    );
    assert!(
        negative_diagonal.edge_orientation().diagonal_negative()
            > negative_diagonal.edge_orientation().diagonal_positive()
    );
    for orientation in [
        horizontal.edge_orientation(),
        vertical.edge_orientation(),
        positive_diagonal.edge_orientation(),
        negative_diagonal.edge_orientation(),
    ] {
        let total = orientation.horizontal()
            + orientation.vertical()
            + orientation.diagonal_positive()
            + orientation.diagonal_negative();
        assert!((total - 1.0).abs() < 0.0001);
    }
}

#[test]
fn gradient_and_ranking_scale_are_invariant_to_proportional_patch_upsampling() {
    let mut outlined_block = vec![0.0_f32; (CELL_WIDTH * CELL_HEIGHT) as usize];
    for y in 3..8 {
        for x in 2..6 {
            outlined_block[(y * CELL_WIDTH + x) as usize] = 1.0;
        }
    }
    let mut thin_vertical_stroke = vec![0.0_f32; (CELL_WIDTH * CELL_HEIGHT) as usize];
    for y in 1..11 {
        thin_vertical_stroke[(y * CELL_WIDTH + 4) as usize] = 1.0;
    }
    let mut positive_diagonal_stroke = vec![0.0_f32; (CELL_WIDTH * CELL_HEIGHT) as usize];
    let mut negative_diagonal_stroke = vec![0.0_f32; (CELL_WIDTH * CELL_HEIGHT) as usize];
    for x in 1..7 {
        positive_diagonal_stroke[((x + 2) * CELL_WIDTH + x) as usize] = 1.0;
        negative_diagonal_stroke[((10 - x) * CELL_WIDTH + x) as usize] = 1.0;
    }
    let patches = vec![
        vec![1.0_f32; (CELL_WIDTH * CELL_HEIGHT) as usize],
        outlined_block,
        thin_vertical_stroke,
        positive_diagonal_stroke,
        negative_diagonal_stroke,
    ];
    for patch in &patches {
        let upscaled = nearest_upscale_2x(patch, CELL_WIDTH as usize, CELL_HEIGHT as usize);
        let cell_resolution = describe(patch, CELL_WIDTH, CELL_HEIGHT);
        let doubled_resolution = describe(&upscaled, CELL_WIDTH * 2, CELL_HEIGHT * 2);
        assert_eq!(
            cell_resolution.mean_coverage(),
            doubled_resolution.mean_coverage()
        );
        assert!(
            (cell_resolution.mean_gradient() - doubled_resolution.mean_gradient()).abs() < 1e-6
        );
        let original_orientation = cell_resolution.edge_orientation();
        let upscaled_orientation = doubled_resolution.edge_orientation();
        for (original, upscaled) in [
            (
                original_orientation.horizontal(),
                upscaled_orientation.horizontal(),
            ),
            (
                original_orientation.vertical(),
                upscaled_orientation.vertical(),
            ),
            (
                original_orientation.diagonal_positive(),
                upscaled_orientation.diagonal_positive(),
            ),
            (
                original_orientation.diagonal_negative(),
                upscaled_orientation.diagonal_negative(),
            ),
        ] {
            assert!((original - upscaled).abs() < 1e-6);
        }
    }

    let glyphs = table(true);
    let weights =
        StructuralWeights::new(0.0, 1.0, 0.0).expect("gradient-only weights normalize to one");
    let candidate_count = glyphs.glyphs().len();
    let coarse_index = StructuralIndex::build(
        &glyphs,
        settings(CELL_WIDTH, CELL_HEIGHT, candidate_count, weights),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("cell-resolution index builds");
    let fine_index = StructuralIndex::build(
        &glyphs,
        settings(CELL_WIDTH * 2, CELL_HEIGHT * 2, candidate_count, weights),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("proportionally upsampled index builds");
    let patch = &patches[1];
    let upscaled = nearest_upscale_2x(patch, CELL_WIDTH as usize, CELL_HEIGHT as usize);
    let coarse_target = describe(patch, CELL_WIDTH, CELL_HEIGHT);
    let fine_target = describe(&upscaled, CELL_WIDTH * 2, CELL_HEIGHT * 2);
    let mut coarse_scratch =
        StructuralScratch::new(candidate_count, &budget(), &CancellationToken::new())
            .expect("coarse candidate scratch is bounded");
    let mut fine_scratch =
        StructuralScratch::new(candidate_count, &budget(), &CancellationToken::new())
            .expect("fine candidate scratch is bounded");
    let coarse_rank = coarse_index
        .shortlist(
            &coarse_target,
            &mut coarse_scratch,
            &budget(),
            &CancellationToken::new(),
        )
        .expect("coarse shortlist is complete")
        .candidates()
        .iter()
        .map(|candidate| (candidate.table_index(), candidate.score().to_bits()))
        .collect::<Vec<_>>();
    let fine_rank = fine_index
        .shortlist(
            &fine_target,
            &mut fine_scratch,
            &budget(),
            &CancellationToken::new(),
        )
        .expect("upsampled shortlist is complete")
        .candidates()
        .iter()
        .map(|candidate| (candidate.table_index(), candidate.score().to_bits()))
        .collect::<Vec<_>>();
    assert_eq!(coarse_rank, fine_rank);
}

#[test]
fn measured_horizontal_vertical_and_diagonal_masks_survive_a_single_candidate_cap() {
    let glyphs = orientation_table();
    let weights =
        StructuralWeights::new(0.0, 0.0, 1.0).expect("orientation-only weights normalize to one");
    let index = StructuralIndex::build(
        &glyphs,
        settings(CELL_WIDTH, CELL_HEIGHT, 1, weights),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("single-candidate orientation index builds");
    let mut scratch = StructuralScratch::new(1, &budget(), &CancellationToken::new())
        .expect("single-candidate orientation scratch is bounded");
    let blank_mask = glyph_slot(&glyphs, ' ');
    let horizontal = glyph_slot(&glyphs, 'H');
    let vertical = glyph_slot(&glyphs, 'V');
    let positive_slope = glyph_slot(&glyphs, '/');
    let negative_slope = glyph_slot(&glyphs, '\\');
    assert_ne!(
        glyphs.glyphs()[horizontal as usize].mask(),
        glyphs.glyphs()[vertical as usize].mask()
    );
    assert_ne!(
        glyphs.glyphs()[positive_slope as usize].mask(),
        glyphs.glyphs()[negative_slope as usize].mask()
    );

    let horizontal_orientation = glyphs.glyphs()[horizontal as usize].edge_orientation();
    let vertical_orientation = glyphs.glyphs()[vertical as usize].edge_orientation();
    assert!(horizontal_orientation.horizontal() > horizontal_orientation.vertical());
    assert!(vertical_orientation.vertical() > vertical_orientation.horizontal());

    let positive_patch = mask_luminance(glyphs.glyphs()[positive_slope as usize].mask());
    let negative_patch = mask_luminance(glyphs.glyphs()[negative_slope as usize].mask());
    let positive_descriptor = describe(&positive_patch, CELL_WIDTH, CELL_HEIGHT);
    let negative_descriptor = describe(&negative_patch, CELL_WIDTH, CELL_HEIGHT);
    assert_ne!(
        positive_descriptor.edge_orientation(),
        negative_descriptor.edge_orientation(),
        "opposite diagonal masks have distinct measured orientation profiles"
    );

    for (character, expected_table_index) in [
        ('H', horizontal),
        ('V', vertical),
        ('/', positive_slope),
        ('\\', negative_slope),
    ] {
        let glyph = glyphs
            .glyphs()
            .iter()
            .find(|glyph| glyph.character() == character)
            .expect("orientation fixture contains every expected mask");
        let target = describe(&mask_luminance(glyph.mask()), CELL_WIDTH, CELL_HEIGHT);
        let shortlist = index
            .shortlist(&target, &mut scratch, &budget(), &CancellationToken::new())
            .expect("exact measured orientation produces a complete shortlist");
        assert_eq!(shortlist.candidates().len(), 1, "{character:?}");
        assert_eq!(
            shortlist.candidates()[0].table_index(),
            expected_table_index,
            "the {character:?} mask survives a single-candidate orientation shortlist"
        );
        assert!(
            shortlist.candidates()[0].score() < 1.0e-6,
            "the exact {character:?} orientation has zero-distance features"
        );
        assert_ne!(
            shortlist.candidates()[0].table_index(),
            blank_mask,
            "directional ink cannot be replaced by the blank mask"
        );
    }
}

#[test]
fn an_exact_measured_mask_survives_a_single_candidate_cap() {
    let glyphs = table(true);
    let weights =
        StructuralWeights::new(0.0, 0.0, 1.0).expect("orientation-only weights normalize to one");
    let index = StructuralIndex::build(
        &glyphs,
        settings(CELL_WIDTH, CELL_HEIGHT, 1, weights),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("single-candidate index builds");
    let mut scratch = StructuralScratch::new(1, &budget(), &CancellationToken::new())
        .expect("single-candidate scratch is bounded");

    for character in ['A', 'B', ' '] {
        let glyph = glyphs
            .glyphs()
            .iter()
            .find(|glyph| glyph.character() == character)
            .expect("fixture contains the measured glyph");
        let target = describe(&mask_luminance(glyph.mask()), CELL_WIDTH, CELL_HEIGHT);
        let shortlist = index
            .shortlist(&target, &mut scratch, &budget(), &CancellationToken::new())
            .expect("exact-mask shortlist returns its measured glyph");
        assert_eq!(
            shortlist.candidates()[0].table_index(),
            glyph_slot(&glyphs, character),
            "the exact {character:?} mask survives a one-candidate cap"
        );
    }
}
#[test]
fn measured_mask_gradients_match_patch_cell_pixel_normalization() {
    let glyphs = table(true);
    let weights =
        StructuralWeights::new(0.0, 1.0, 0.0).expect("gradient-only weights normalize to one");
    let candidate_count = glyphs.glyphs().len();
    let index = StructuralIndex::build(
        &glyphs,
        settings(CELL_WIDTH, CELL_HEIGHT, candidate_count, weights),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("gradient index builds from the measured masks");
    let mut scratch = StructuralScratch::new(candidate_count, &budget(), &CancellationToken::new())
        .expect("full-repertoire gradient scratch is bounded");

    for character in ['A', 'B', ' '] {
        let expected_table_index = glyph_slot(&glyphs, character);
        let target = describe(
            &mask_luminance(glyphs.glyphs()[expected_table_index as usize].mask()),
            CELL_WIDTH,
            CELL_HEIGHT,
        );
        let shortlist = index
            .shortlist(&target, &mut scratch, &budget(), &CancellationToken::new())
            .expect("exact mask patch has a complete gradient shortlist");
        let measured = shortlist
            .candidates()
            .iter()
            .find(|candidate| candidate.table_index() == expected_table_index)
            .expect("full shortlist retains the exact measured mask");
        assert!(
            measured.score() < 1.0e-6,
            "patch and measured-mask gradients share cell-pixel normalization for {character:?}"
        );
    }
}

#[test]
fn ties_repeat_in_font_index_order_and_limits_are_validated() {
    let glyphs = table(false);
    let weights =
        StructuralWeights::new(1.0, 0.0, 0.0).expect("coverage-only weights normalize to one");
    let full_cap = glyphs.glyphs().len();
    let full_index = StructuralIndex::build(
        &glyphs,
        settings(CELL_WIDTH, CELL_HEIGHT, full_cap, weights),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("full repertoire limit is allowed");
    let mut first_scratch = StructuralScratch::new(full_cap, &budget(), &CancellationToken::new())
        .expect("full-repertoire scratch is bounded");
    let mut second_scratch = StructuralScratch::new(full_cap, &budget(), &CancellationToken::new())
        .expect("repeated shortlist has reusable scratch");
    let a = glyph_slot(&glyphs, 'A');
    let b = glyph_slot(&glyphs, 'B');
    let a_glyph = &glyphs.glyphs()[a as usize];
    let b_glyph = &glyphs.glyphs()[b as usize];
    assert_eq!(
        a_glyph.mask(),
        b_glyph.mask(),
        "fixture A and B are exact mask ties"
    );
    assert!(a_glyph.glyph_index() < b_glyph.glyph_index());
    let target = describe(
        &vec![0.0_f32; (CELL_WIDTH * CELL_HEIGHT) as usize],
        CELL_WIDTH,
        CELL_HEIGHT,
    );
    let first = full_index
        .shortlist(
            &target,
            &mut first_scratch,
            &budget(),
            &CancellationToken::new(),
        )
        .expect("complete shortlist is nonempty");
    let second = full_index
        .shortlist(
            &target,
            &mut second_scratch,
            &budget(),
            &CancellationToken::new(),
        )
        .expect("repeated shortlist is complete");
    assert_eq!(
        first
            .candidates()
            .iter()
            .map(|candidate| (candidate.table_index(), candidate.score().to_bits()))
            .collect::<Vec<_>>(),
        second
            .candidates()
            .iter()
            .map(|candidate| (candidate.table_index(), candidate.score().to_bits()))
            .collect::<Vec<_>>()
    );

    let a_score = first
        .candidates()
        .iter()
        .find(|candidate| candidate.table_index() == a)
        .expect("A is present in the full shortlist")
        .score();
    let b_score = first
        .candidates()
        .iter()
        .find(|candidate| candidate.table_index() == b)
        .expect("B is present in the full shortlist")
        .score();
    assert_eq!(
        a_score, b_score,
        "identical masks receive equal descriptor scores"
    );
    let a_position = first
        .candidates()
        .iter()
        .position(|candidate| candidate.table_index() == a)
        .expect("A is present in the full shortlist");
    let b_position = first
        .candidates()
        .iter()
        .position(|candidate| candidate.table_index() == b)
        .expect("B is present in the full shortlist");
    assert!(
        a_position < b_position,
        "the lower font glyph index leads the equal-score candidates"
    );

    let two_index = StructuralIndex::build(
        &glyphs,
        settings(CELL_WIDTH, CELL_HEIGHT, 2, weights),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("two-candidate cap is valid");
    let mut two_scratch = StructuralScratch::new(2, &budget(), &CancellationToken::new())
        .expect("two-candidate scratch is bounded");
    let tied = two_index
        .shortlist(
            &target,
            &mut two_scratch,
            &budget(),
            &CancellationToken::new(),
        )
        .expect("two candidates are returned");
    assert_eq!(tied.candidates().len(), 2);
    assert!(
        tied.candidates()
            .iter()
            .any(|candidate| candidate.table_index() == a)
    );
    assert!(
        !tied
            .candidates()
            .iter()
            .any(|candidate| candidate.table_index() == b),
        "font glyph index selects A over B when the final slot breaks their exact score tie"
    );
    assert_eq!(MAX_STRUCTURAL_CANDIDATES, 4096);
    assert!(full_cap <= MAX_STRUCTURAL_CANDIDATES);
    assert_eq!(
        StructuralSettings::new(
            PatchDimensions::new(CELL_WIDTH, CELL_HEIGHT).expect("dimensions are valid"),
            0,
            weights,
        ),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    assert_eq!(
        StructuralSettings::new(
            PatchDimensions::new(CELL_WIDTH, CELL_HEIGHT).expect("dimensions are valid"),
            MAX_STRUCTURAL_CANDIDATES + 1,
            weights,
        ),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    let too_many = settings(CELL_WIDTH, CELL_HEIGHT, full_cap + 1, weights);
    let error = StructuralIndex::build(&glyphs, too_many, &budget(), &CancellationToken::new())
        .expect_err("a candidate limit larger than the measured table is rejected");
    assert_eq!(
        error,
        Error::Malformed(MalformedReason::InvalidConfiguration)
    );
}

#[test]
fn weights_and_semantic_identity_cover_all_descriptor_controls() {
    let weights =
        StructuralWeights::new(1.0, 2.0, 1.0).expect("finite positive weights are normalized");
    assert_eq!(weights.coverage(), 0.25);
    assert_eq!(weights.gradient(), 0.5);
    assert_eq!(weights.orientation(), 0.25);
    assert_eq!(
        StructuralWeights::new(0.0, 0.0, 0.0),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    assert_eq!(
        StructuralWeights::new(f32::NAN, 1.0, 1.0),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    assert_eq!(
        StructuralWeights::new(f32::INFINITY, 1.0, 1.0),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    assert_eq!(
        StructuralWeights::new(-1.0, 1.0, 1.0),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    );

    let glyphs = table(false);
    let baseline = StructuralIndex::build(
        &glyphs,
        settings(CELL_WIDTH, CELL_HEIGHT, 1, StructuralWeights::default()),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("baseline index builds")
    .identity();
    let changed_patch_size = StructuralIndex::build(
        &glyphs,
        settings(4, 6, 1, StructuralWeights::default()),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("alternate patch geometry builds")
    .identity();
    let changed_candidate_limit = StructuralIndex::build(
        &glyphs,
        settings(CELL_WIDTH, CELL_HEIGHT, 2, StructuralWeights::default()),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("alternate candidate cap builds")
    .identity();
    let changed_weights = StructuralIndex::build(
        &glyphs,
        settings(
            CELL_WIDTH,
            CELL_HEIGHT,
            1,
            StructuralWeights::new(0.0, 1.0, 0.0).expect("valid feature weights"),
        ),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("alternate scoring controls build")
    .identity();
    let same_masks_reordered = build_glyph_table(
        &synthetic_font(false),
        " BA",
        &GlyphConfig::new(8.0, CELL_WIDTH, CELL_HEIGHT, 9).expect("fixture geometry is valid"),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("reordered fixture repertoire builds");
    let reordered_identity = StructuralIndex::build(
        &same_masks_reordered,
        settings(CELL_WIDTH, CELL_HEIGHT, 1, StructuralWeights::default()),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("reordered repertoire index builds")
    .identity();
    let changed_mask_glyphs = table(true);
    assert_eq!(changed_mask_glyphs.cell_width(), glyphs.cell_width());
    assert_eq!(changed_mask_glyphs.cell_height(), glyphs.cell_height());
    assert_ne!(
        glyphs.glyphs()[glyph_slot(&glyphs, 'B') as usize].mask(),
        changed_mask_glyphs.glyphs()[glyph_slot(&changed_mask_glyphs, 'B') as usize].mask(),
        "the changed-mask fixture really changes the measured B raster"
    );
    let changed_mask_identity = StructuralIndex::build(
        &changed_mask_glyphs,
        settings(CELL_WIDTH, CELL_HEIGHT, 1, StructuralWeights::default()),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("same-geometry changed masks build")
    .identity();
    let changed_repertoire = build_glyph_table(
        &synthetic_font(false),
        "A ",
        &GlyphConfig::new(8.0, CELL_WIDTH, CELL_HEIGHT, 9).expect("fixture geometry is valid"),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("same-geometry reduced repertoire builds");
    assert_eq!(changed_repertoire.glyphs().len(), glyphs.glyphs().len() - 1);
    assert!(
        changed_repertoire
            .glyphs()
            .iter()
            .all(|glyph| glyph.character() != 'B'),
        "the repertoire fixture really removes B"
    );
    let changed_repertoire_identity = StructuralIndex::build(
        &changed_repertoire,
        settings(CELL_WIDTH, CELL_HEIGHT, 1, StructuralWeights::default()),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("changed repertoire index builds")
    .identity();
    let wider_glyphs = build_glyph_table(
        &synthetic_font(false),
        "AB ",
        &GlyphConfig::new(8.0, CELL_WIDTH + 1, CELL_HEIGHT, 9)
            .expect("alternate measured geometry is valid"),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("alternate measured masks build");
    let changed_cell_geometry = StructuralIndex::build(
        &wider_glyphs,
        settings(CELL_WIDTH, CELL_HEIGHT, 1, StructuralWeights::default()),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("different mask geometry builds")
    .identity();

    assert_ne!(baseline, changed_patch_size);
    assert_ne!(baseline, changed_candidate_limit);
    assert_ne!(baseline, changed_weights);
    assert_eq!(baseline, reordered_identity);
    assert_ne!(baseline, changed_mask_identity);
    assert_ne!(baseline, changed_repertoire_identity);
    assert_ne!(baseline, changed_cell_geometry);
}

#[test]
fn index_work_budget_covers_mask_hash_and_gradient_neighborhoods() {
    let glyphs = table(false);
    let weights = StructuralWeights::default();
    let configuration = settings(CELL_WIDTH, CELL_HEIGHT, 1, weights);
    let mask_pixels = glyphs
        .glyphs()
        .iter()
        .map(|glyph| u64::try_from(glyph.mask().len()).expect("fixture mask length fits in u64"))
        .sum::<u64>();
    let record_count =
        u64::try_from(glyphs.glyphs().len()).expect("fixture glyph count fits in u64");
    let work = mask_pixels * 5 + record_count * 2;
    let below_budget = Budget::new(8_000_000, 64_000_000, work - 1);
    let error = StructuralIndex::build(
        &glyphs,
        configuration,
        &below_budget,
        &CancellationToken::new(),
    )
    .expect_err("one unit below the mask-work bound rejects the index");
    assert_eq!(error, Error::BudgetExceeded(BudgetKind::WorkUnits));
    let exact_budget = Budget::new(8_000_000, 64_000_000, work);
    let index = StructuralIndex::build(
        &glyphs,
        configuration,
        &exact_budget,
        &CancellationToken::new(),
    )
    .expect("exact mask scan and gradient work budget accepts the index");
    assert_eq!(index.glyph_count(), glyphs.glyphs().len());
}

#[test]
fn cancellation_and_budget_failures_publish_no_partial_outputs() {
    let glyphs = table(false);
    let settings = settings(CELL_WIDTH, CELL_HEIGHT, 1, StructuralWeights::default());
    let patch = vec![0.0_f32; (CELL_WIDTH * CELL_HEIGHT) as usize];
    let patch_dimensions =
        PatchDimensions::new(CELL_WIDTH, CELL_HEIGHT).expect("fixture dimensions are valid");
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        StructuralDescriptor::from_luminance(
            &patch,
            patch_dimensions,
            (CELL_WIDTH, CELL_HEIGHT),
            1.0,
            0.0,
            &budget(),
            &cancelled,
        ),
        Err(Error::Cancelled)
    );
    assert_eq!(
        StructuralIndex::build(&glyphs, settings, &budget(), &cancelled)
            .expect_err("cancelled descriptor construction does not publish an index"),
        Error::Cancelled
    );

    let index = StructuralIndex::build(&glyphs, settings, &budget(), &CancellationToken::new())
        .expect("valid index builds before shortlist cancellation");
    assert_eq!(
        StructuralIndex::build(
            &glyphs,
            settings,
            &Budget::new(0, 0, u64::MAX),
            &CancellationToken::new(),
        )
        .expect_err("retained index storage is budgeted before allocation"),
        Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
    let target = describe(&patch, CELL_WIDTH, CELL_HEIGHT);
    let mut scratch = StructuralScratch::new(1, &budget(), &CancellationToken::new())
        .expect("bounded scratch allocates");
    assert_eq!(
        index
            .shortlist(&target, &mut scratch, &budget(), &cancelled)
            .expect_err("cancelled ranking does not publish a shortlist"),
        Error::Cancelled
    );

    assert_eq!(
        index
            .shortlist(&target, &mut scratch, &budget(), &CancellationToken::new(),)
            .expect("scratch remains reusable after a cancelled ranking")
            .candidates()
            .len(),
        1
    );
    assert_eq!(
        index
            .shortlist(
                &target,
                &mut scratch,
                &Budget::new(0, 0, u64::MAX),
                &CancellationToken::new(),
            )
            .expect_err("retained index and scratch buffers exceed this byte budget"),
        Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
    assert_eq!(
        index
            .shortlist(
                &target,
                &mut scratch,
                &Budget::new(8_000_000, 64_000_000, 11),
                &CancellationToken::new(),
            )
            .expect_err("rank work is charged before candidate scanning"),
        Error::BudgetExceeded(BudgetKind::WorkUnits)
    );

    let low_work = Budget::new(8_000_000, 64_000_000, 1);
    assert_eq!(
        StructuralIndex::build(&glyphs, settings, &low_work, &CancellationToken::new())
            .expect_err("descriptor work is checked before allocation"),
        Error::BudgetExceeded(BudgetKind::WorkUnits)
    );
    assert_eq!(
        StructuralDescriptor::from_luminance(
            &patch,
            patch_dimensions,
            (CELL_WIDTH, CELL_HEIGHT),
            1.0,
            0.0,
            &low_work,
            &CancellationToken::new(),
        ),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    assert_eq!(
        StructuralScratch::new(1, &Budget::new(0, 0, 1), &CancellationToken::new(),)
            .expect_err("shortlist scratch respects the raster-byte budget"),
        Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
}
#[test]
fn normalized_ink_descriptors_are_invariant_to_contrast_and_foreground_polarity() {
    let glyphs = orientation_table();
    for character in ['H', 'V', '/', '\\'] {
        let glyph = glyphs
            .glyphs()
            .iter()
            .find(|glyph| glyph.character() == character)
            .expect("orientation fixture contains every expected mask");
        let coverage = mask_luminance(glyph.mask());
        let reference = describe(&coverage, CELL_WIDTH, CELL_HEIGHT);
        for (foreground, background) in [(0.0, 1.0), (0.75, 0.25)] {
            let luminance = coverage
                .iter()
                .map(|value| background + (foreground - background) * value)
                .collect::<Vec<_>>();
            let normalized = StructuralDescriptor::from_luminance(
                &luminance,
                PatchDimensions::new(CELL_WIDTH, CELL_HEIGHT)
                    .expect("fixture patch dimensions are valid"),
                (CELL_WIDTH, CELL_HEIGHT),
                foreground,
                background,
                &budget(),
                &CancellationToken::new(),
            )
            .expect("finite foreground/background pair normalizes ink polarity");

            assert!((reference.mean_coverage() - normalized.mean_coverage()).abs() < 1.0e-5);
            assert!((reference.mean_gradient() - normalized.mean_gradient()).abs() < 1.0e-5);
            let reference_edges = reference.edge_orientation();
            let normalized_edges = normalized.edge_orientation();
            for (expected, actual) in [
                (reference_edges.horizontal(), normalized_edges.horizontal()),
                (reference_edges.vertical(), normalized_edges.vertical()),
                (
                    reference_edges.diagonal_positive(),
                    normalized_edges.diagonal_positive(),
                ),
                (
                    reference_edges.diagonal_negative(),
                    normalized_edges.diagonal_negative(),
                ),
            ] {
                assert!((expected - actual).abs() < 1.0e-5);
            }
        }
    }
}

#[test]
fn patch_area_resampling_checks_unequal_geometry_work_and_overflow() {
    let dimensions = PatchDimensions::new(64, 1).expect("maximal-width patch is valid");
    let mut patch = vec![0.0_f32; 64];
    patch[32..].fill(1.0);
    let exact_work = 64 + 64 * (65 * 2 * 5 + 8);
    let below_budget = Budget::new(0, 0, exact_work - 1);
    assert_eq!(
        StructuralDescriptor::from_luminance(
            &patch,
            dimensions,
            (1, 64),
            1.0,
            0.0,
            &below_budget,
            &CancellationToken::new(),
        ),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    let exact_budget = Budget::new(0, 0, exact_work);
    let integrated = StructuralDescriptor::from_luminance(
        &patch,
        dimensions,
        (1, 64),
        1.0,
        0.0,
        &exact_budget,
        &CancellationToken::new(),
    )
    .expect("exact bounded overlap-work budget accepts unequal dimensions");
    assert_eq!(integrated.mean_coverage(), 0.5);
    assert_eq!(integrated.mean_gradient(), 1.0 / 128.0);
    assert_eq!(integrated.edge_orientation().horizontal(), 1.0);
    assert_eq!(integrated.edge_orientation().vertical(), 0.0);

    let tall_dimensions = PatchDimensions::new(1, 64).expect("maximal-height patch is valid");
    let mut tall_patch = vec![0.0_f32; 64];
    tall_patch[32..].fill(1.0);
    let transposed = StructuralDescriptor::from_luminance(
        &tall_patch,
        tall_dimensions,
        (64, 1),
        1.0,
        0.0,
        &exact_budget,
        &CancellationToken::new(),
    )
    .expect("transposed unequal dimensions remain within the same work bound");
    assert_eq!(transposed.mean_coverage(), 0.5);
    assert_eq!(transposed.mean_gradient(), 1.0 / 128.0);
    assert_eq!(transposed.edge_orientation().horizontal(), 0.0);
    assert_eq!(transposed.edge_orientation().vertical(), 1.0);

    assert_eq!(
        StructuralDescriptor::from_luminance(
            &[0.0],
            PatchDimensions::new(1, 1).expect("one-sample patch is valid"),
            (u32::MAX, u32::MAX),
            1.0,
            0.0,
            &Budget::new(u64::MAX, 0, u64::MAX),
            &CancellationToken::new(),
        ),
        Err(Error::SizeOverflow),
        "unrepresentable resampling work is rejected before visiting cell pixels"
    );
}

#[test]
fn scratch_reuses_candidate_storage_and_respects_exact_retained_memory_budgets() {
    let candidate_limit = 2;
    let requested_bytes = u64::try_from(
        candidate_limit * 2 * std::mem::size_of::<StructuralCandidate>()
            + std::mem::size_of::<StructuralScratch>(),
    )
    .expect("candidate buffers and scratch owner bytes fit in u64");
    let below_memory = Budget::new(u64::MAX, requested_bytes - 1, u64::MAX);
    assert_eq!(
        StructuralScratch::new(candidate_limit, &below_memory, &CancellationToken::new(),)
            .expect_err("both candidate buffers are charged before allocation"),
        Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
    let exact_memory = Budget::new(u64::MAX, requested_bytes, u64::MAX);
    let mut scratch =
        StructuralScratch::new(candidate_limit, &exact_memory, &CancellationToken::new())
            .expect("both preallocated candidate buffers fit the exact budget");

    let glyphs = table(false);
    let index = StructuralIndex::build(
        &glyphs,
        settings(
            CELL_WIDTH,
            CELL_HEIGHT,
            candidate_limit,
            StructuralWeights::default(),
        ),
        &budget(),
        &CancellationToken::new(),
    )
    .expect("candidate index builds for repeated scratch use");
    let first_target = describe(
        &vec![0.0_f32; (CELL_WIDTH * CELL_HEIGHT) as usize],
        CELL_WIDTH,
        CELL_HEIGHT,
    );
    let (storage, first_result) = {
        let shortlist = index
            .shortlist(
                &first_target,
                &mut scratch,
                &budget(),
                &CancellationToken::new(),
            )
            .expect("first shortlist fills reusable storage");
        (
            shortlist.candidates().as_ptr(),
            shortlist
                .candidates()
                .iter()
                .map(|candidate| (candidate.table_index(), candidate.score().to_bits()))
                .collect::<Vec<_>>(),
        )
    };
    let second_target = describe(
        &mask_luminance(glyphs.glyphs()[glyph_slot(&glyphs, 'A') as usize].mask()),
        CELL_WIDTH,
        CELL_HEIGHT,
    );
    let second = index
        .shortlist(
            &second_target,
            &mut scratch,
            &budget(),
            &CancellationToken::new(),
        )
        .expect("second shortlist reuses and overwrites candidate storage");
    assert_eq!(second.candidates().as_ptr(), storage);
    assert_eq!(second.candidates().len(), candidate_limit);
    let second_result = second
        .candidates()
        .iter()
        .map(|candidate| (candidate.table_index(), candidate.score().to_bits()))
        .collect::<Vec<_>>();
    assert_ne!(
        first_result, second_result,
        "new ranking replaces stale candidates"
    );
}
