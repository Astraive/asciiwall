use ascii_convert::{
    ColorFitError, ColorFitStrategy, EncodedSrgb, GradientStop, LinearRgb, Palette,
    PaletteDefinition, PaletteDistanceSpace, PaletteError, PaletteKind, MAX_GRADIENT_STOPS,
    MAX_PALETTE_COLORS, MAX_PALETTE_PAIR_RESOLUTION_WORK_UNITS,
    MAX_PALETTE_RESOLUTION_WORK_UNITS, decode_srgb, encode_srgb,
    estimate_color_fit_work, fit_color_patch,
};
use ascii_core::{Budget, BudgetKind, CancellationToken, Error};

const LARGE_BUDGET: u64 = 100_000_000;

fn color(red: f64, green: f64, blue: f64) -> LinearRgb {
    LinearRgb::new(red, green, blue).expect("synthetic color is in range")
}

fn encoded_color(red: u8, green: u8, blue: u8) -> LinearRgb {
    decode_srgb(
        EncodedSrgb::new(
            f64::from(red) / 255.0,
            f64::from(green) / 255.0,
            f64::from(blue) / 255.0,
        )
        .expect("synthetic encoded color is in range"),
    )
}

fn budget(work_units: u64) -> Budget {
    Budget::new(LARGE_BUDGET, LARGE_BUDGET, work_units)
}

fn palette(definition: PaletteDefinition<'_>, space: PaletteDistanceSpace) -> Palette {
    let cancellation = CancellationToken::new();
    Palette::new(definition, space, &budget(LARGE_BUDGET), &cancellation)
        .expect("synthetic palette is valid")
}

fn close(actual: f64, expected: f64, tolerance: f64) {
    assert!((actual - expected).abs() <= tolerance, "{actual} != {expected}");
}

fn encoded_distance_squared(left: LinearRgb, right: LinearRgb) -> f64 {
    let left = encode_srgb(left);
    let right = encode_srgb(right);
    (left.red() - right.red()).powi(2)
        + (left.green() - right.green()).powi(2)
        + (left.blue() - right.blue()).powi(2)
}

#[test]
fn original_and_monochrome_preserve_their_distinct_pair_semantics() {
    let original = palette(
        PaletteDefinition::Original,
        PaletteDistanceSpace::LinearRgb,
    );
    let mono_fg = color(1.0, 0.1, 0.0);
    let mono_bg = color(0.0, 0.1, 1.0);
    let source_fg = color(0.7, 0.2, 0.1);
    let source_bg = color(0.1, 0.2, 0.7);
    let cancellation = CancellationToken::new();
    let original_pair = original
        .resolve_pair(source_fg, source_bg, &budget(0), &cancellation)
        .expect("original mode needs no search work");
    assert_eq!(original_pair.foreground().color(), source_fg);
    assert_eq!(original_pair.background().color(), source_bg);

    let monochrome = palette(
        PaletteDefinition::Monochrome {
            foreground: mono_fg,
            background: mono_bg,
        },
        PaletteDistanceSpace::EncodedSrgb,
    );
    let mono_pair = monochrome
        .resolve_pair(source_fg, source_bg, &budget(0), &cancellation)
        .expect("monochrome mode returns its explicit pair");
    assert_eq!(monochrome.kind(), PaletteKind::Monochrome);
    assert_eq!(mono_pair.foreground().color(), mono_fg);
    assert_eq!(mono_pair.background().color(), mono_bg);
}

#[test]
fn fixed_palette_ties_are_stable_and_distance_space_is_part_of_identity() {
    let colors = [color(1.0, 0.0, 0.0), color(0.0, 0.0, 1.0)];
    let linear = palette(
        PaletteDefinition::Fixed(&colors),
        PaletteDistanceSpace::LinearRgb,
    );
    let encoded = palette(
        PaletteDefinition::Fixed(&colors),
        PaletteDistanceSpace::EncodedSrgb,
    );
    let cancellation = CancellationToken::new();
    let midpoint = color(0.5, 0.0, 0.5);
    for _ in 0..8 {
        let match_color = linear
            .resolve(midpoint, &budget(6), &cancellation)
            .expect("two fixed colors fit the search budget");
        assert_eq!(match_color.index(), Some(0));
        assert_eq!(match_color.color(), colors[0]);
    }
    assert_eq!(
        linear
            .resolve(midpoint, &budget(5), &cancellation)
            .expect_err("palette lookup rejects insufficient work before iteration"),
        PaletteError::Core(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    assert_ne!(linear.cache_identity(), encoded.cache_identity());
    let duplicate_colors = [LinearRgb::BLACK, LinearRgb::BLACK];
    let duplicate_palette = palette(
        PaletteDefinition::Fixed(&duplicate_colors),
        PaletteDistanceSpace::LinearRgb,
    );
    let duplicate_match = duplicate_palette
        .resolve(LinearRgb::BLACK, &budget(6), &cancellation)
        .expect("duplicate colors are accepted");
    assert_eq!(duplicate_match.index(), Some(0));
}

#[test]
fn ansi_palettes_resolve_explicit_xterm_colors_and_report_terminal_caveat() {
    let cancellation = CancellationToken::new();
    let ansi16 = palette(
        PaletteDefinition::Ansi16,
        PaletteDistanceSpace::LinearRgb,
    );
    let black = ansi16
        .resolve(LinearRgb::BLACK, &budget(48), &cancellation)
        .expect("ANSI-16 lookup is bounded");
    assert_eq!(black.index(), Some(0));
    assert_eq!(black.color(), LinearRgb::BLACK);
    assert!(ansi16.terminal_appearance_notice().is_some());

    let ansi256 = palette(
        PaletteDefinition::Ansi256,
        PaletteDistanceSpace::LinearRgb,
    );
    let cube_color = encoded_color(215, 135, 0);
    let resolved = ansi256
        .resolve(cube_color, &budget(768), &cancellation)
        .expect("ANSI-256 cube lookup is bounded");
    assert_eq!(resolved.index(), Some(172));
    assert_eq!(resolved.color(), cube_color);
    assert_eq!(ansi256.kind(), PaletteKind::Ansi256);
}

#[test]
fn gradient_requires_ordered_distinct_positions_and_interpolates_linear_light_endpoints() {
    let stops = [
        GradientStop::new(0.0, LinearRgb::BLACK).expect("valid start"),
        GradientStop::new(1.0, LinearRgb::WHITE).expect("valid end"),
    ];
    let gradient = palette(
        PaletteDefinition::Gradient(&stops),
        PaletteDistanceSpace::LinearRgb,
    );
    let cancellation = CancellationToken::new();
    let middle = gradient
        .resolve(color(0.25, 0.25, 0.25), &budget(3), &cancellation)
        .expect("linear gradient projection is exact");
    close(middle.color().red(), 0.25, 1.0e-12);
    close(middle.color().green(), 0.25, 1.0e-12);
    close(middle.color().blue(), 0.25, 1.0e-12);
    close(middle.gradient_position().expect("gradient position"), 0.25, 1.0e-12);


    assert_eq!(
        GradientStop::new(f64::NAN, LinearRgb::BLACK),
        Err(PaletteError::InvalidDefinition)
    );
    assert_eq!(
        GradientStop::new(f64::INFINITY, LinearRgb::BLACK),
        Err(PaletteError::InvalidDefinition)
    );
    assert_eq!(
        GradientStop::new(1.1, LinearRgb::BLACK),
        Err(PaletteError::InvalidDefinition)
    );
    let duplicate_positions = [
        GradientStop::new(0.0, LinearRgb::BLACK).expect("valid start"),
        GradientStop::new(0.5, color(0.3, 0.3, 0.3)).expect("valid stop"),
        GradientStop::new(0.5, color(0.7, 0.7, 0.7)).expect("position is individually valid"),
        GradientStop::new(1.0, LinearRgb::WHITE).expect("valid end"),
    ];
    let error = Palette::new(
        PaletteDefinition::Gradient(&duplicate_positions),
        PaletteDistanceSpace::LinearRgb,
        &budget(LARGE_BUDGET),
        &cancellation,
    )
    .expect_err("duplicate ordered positions are malformed");
    assert_eq!(error, PaletteError::InvalidDefinition);

    let unsorted = [
        GradientStop::new(0.0, LinearRgb::BLACK).expect("valid start"),
        GradientStop::new(0.8, color(0.8, 0.8, 0.8)).expect("valid position"),
        GradientStop::new(0.7, color(0.7, 0.7, 0.7)).expect("valid position"),
        GradientStop::new(1.0, LinearRgb::WHITE).expect("valid end"),
    ];
    assert_eq!(
        Palette::new(
            PaletteDefinition::Gradient(&unsorted),
            PaletteDistanceSpace::LinearRgb,
            &budget(LARGE_BUDGET),
            &cancellation,
        )
        .expect_err("unsorted stops fail validation"),
        PaletteError::InvalidDefinition
    );
    let missing_endpoint = [
        GradientStop::new(0.2, color(0.2, 0.2, 0.2)).expect("valid position"),
        GradientStop::new(1.0, LinearRgb::WHITE).expect("valid end"),
    ];
    assert_eq!(
        Palette::new(
            PaletteDefinition::Gradient(&missing_endpoint),
            PaletteDistanceSpace::LinearRgb,
            &budget(LARGE_BUDGET),
            &cancellation,
        )
        .expect_err("gradient must begin at position zero"),
        PaletteError::InvalidDefinition
    );

    let duplicate_colors = [
        GradientStop::new(0.0, LinearRgb::BLACK).expect("valid start"),
        GradientStop::new(0.5, LinearRgb::BLACK).expect("valid duplicate color"),
        GradientStop::new(1.0, LinearRgb::BLACK).expect("valid end"),
    ];
    let constant_gradient = palette(
        PaletteDefinition::Gradient(&duplicate_colors),
        PaletteDistanceSpace::LinearRgb,
    );
    let match_color = constant_gradient
        .resolve(LinearRgb::BLACK, &budget(6), &cancellation)
        .expect("duplicate gradient colors are valid");
    assert_eq!(match_color.gradient_position(), Some(0.0));
}

#[test]
fn encoded_gradient_search_finds_global_minimum_without_unimodality_assumptions() {
    let stops = [
        GradientStop::new(0.0, color(0.345_250_081, 0.016_078_705, 0.188_061_400))
            .expect("valid start"),
        GradientStop::new(1.0, color(0.000_904_923, 0.095_861_072, 0.860_698_881))
            .expect("valid end"),
    ];
    let gradient = palette(
        PaletteDefinition::Gradient(&stops),
        PaletteDistanceSpace::EncodedSrgb,
    );
    let requested = color(0.000_244_244, 0.304_238_494, 0.024_489_139);
    let work = gradient.resolution_work_units();
    assert_eq!(work, 513);
    let cancellation = CancellationToken::new();
    let resolved = gradient
        .resolve(requested, &budget(work), &cancellation)
        .expect("bounded global search resolves this gradient");
    let position = resolved.gradient_position().expect("gradient position");
    assert!(position > 0.95, "expected the global basin near the end, got {position}");
    let reference_parameter = 0.976;
    let reference = color(
        stops[0].color().red()
            + (stops[1].color().red() - stops[0].color().red()) * reference_parameter,
        stops[0].color().green()
            + (stops[1].color().green() - stops[0].color().green()) * reference_parameter,
        stops[0].color().blue()
            + (stops[1].color().blue() - stops[0].color().blue()) * reference_parameter,
    );
    assert!(
        encoded_distance_squared(requested, resolved.color())
            <= encoded_distance_squared(requested, reference) + 1.0e-6
    );
    assert_eq!(
        gradient
            .resolve(requested, &budget(work - 1), &cancellation)
            .expect_err("encoded search rejects a short work budget"),
        PaletteError::Core(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
}

#[test]
fn encoded_gradient_interval_bounds_preserve_a_nonzero_endpoint_minimum() {
    let stops = [
        GradientStop::new(0.0, color(0.5, 0.0, 0.0)).expect("valid start"),
        GradientStop::new(1.0, color(0.4, 0.01, 0.0)).expect("valid end"),
    ];
    let gradient = palette(
        PaletteDefinition::Gradient(&stops),
        PaletteDistanceSpace::EncodedSrgb,
    );
    let requested = color(1.0, 0.001, 0.0);
    let resolved = gradient
        .resolve(
            requested,
            &budget(gradient.resolution_work_units()),
            &CancellationToken::new(),
        )
        .expect("interval bounds tighten within the search limit");
    assert_eq!(resolved.color(), stops[0].color());
    assert_eq!(resolved.gradient_position(), Some(0.0));
    assert!(encoded_distance_squared(requested, resolved.color()) > 0.0);
}

#[test]
fn encoded_gradient_exact_ties_keep_the_earliest_segment() {
    let stops = [
        GradientStop::new(0.0, LinearRgb::BLACK).expect("valid start"),
        GradientStop::new(0.5, color(0.0001, 0.0, 0.0)).expect("valid middle"),
        GradientStop::new(1.0, color(0.00005, 0.0, 0.0)).expect("valid end"),
    ];
    let gradient = palette(
        PaletteDefinition::Gradient(&stops),
        PaletteDistanceSpace::EncodedSrgb,
    );
    let exact_color = color(0.00005, 0.0, 0.0);
    let resolved = gradient
        .resolve(
            exact_color,
            &budget(gradient.resolution_work_units()),
            &CancellationToken::new(),
        )
        .expect("exact matching segments resolve deterministically");
    assert_eq!(resolved.color(), exact_color);
    assert_eq!(resolved.gradient_position(), Some(0.25));
}

#[test]
fn encoded_gradient_tiny_exact_match_retains_earliest_tied_segment() {
    let stops = [
        GradientStop::new(0.0, LinearRgb::BLACK).expect("valid start"),
        GradientStop::new(0.5, color(1.0e-200, 0.0, 0.0)).expect("valid middle"),
        GradientStop::new(1.0, color(5.0e-201, 0.0, 0.0)).expect("valid end"),
    ];
    let gradient = palette(
        PaletteDefinition::Gradient(&stops),
        PaletteDistanceSpace::EncodedSrgb,
    );
    let requested = color(5.0e-201, 0.0, 0.0);
    let resolved = gradient
        .resolve(
            requested,
            &budget(gradient.resolution_work_units()),
            &CancellationToken::new(),
        )
        .expect("tiny finite colors remain exactly searchable");
    assert_eq!(resolved.color(), requested);
    assert_eq!(resolved.gradient_position(), Some(0.25));
}

#[test]
fn palette_resolution_work_covers_each_mode_and_cancellation() {
    let fixed_colors = [LinearRgb::BLACK, LinearRgb::WHITE];
    let linear_stops = [
        GradientStop::new(0.0, LinearRgb::BLACK).expect("valid start"),
        GradientStop::new(1.0, LinearRgb::WHITE).expect("valid end"),
    ];
    let original = palette(
        PaletteDefinition::Original,
        PaletteDistanceSpace::LinearRgb,
    );
    let monochrome = palette(
        PaletteDefinition::Monochrome {
            foreground: LinearRgb::BLACK,
            background: LinearRgb::WHITE,
        },
        PaletteDistanceSpace::LinearRgb,
    );
    let fixed = palette(
        PaletteDefinition::Fixed(&fixed_colors),
        PaletteDistanceSpace::LinearRgb,
    );
    let ansi16 = palette(
        PaletteDefinition::Ansi16,
        PaletteDistanceSpace::LinearRgb,
    );
    let ansi256 = palette(
        PaletteDefinition::Ansi256,
        PaletteDistanceSpace::LinearRgb,
    );
    let linear_gradient = palette(
        PaletteDefinition::Gradient(&linear_stops),
        PaletteDistanceSpace::LinearRgb,
    );
    let encoded_gradient = palette(
        PaletteDefinition::Gradient(&linear_stops),
        PaletteDistanceSpace::EncodedSrgb,
    );
    let modes = [
        (&original, 0),
        (&monochrome, 6),
        (&fixed, 6),
        (&ansi16, 48),
        (&ansi256, 768),
        (&linear_gradient, 3),
        (&encoded_gradient, 513),
    ];
    let cancellation = CancellationToken::new();
    for (palette, expected_work) in modes {
        assert_eq!(palette.resolution_work_units(), expected_work);
        palette
            .resolve(LinearRgb::BLACK, &budget(expected_work), &cancellation)
            .expect("the declared maximum resolution work is sufficient");
        if expected_work > 0 {
            assert_eq!(
                palette
                    .resolve(
                        LinearRgb::BLACK,
                        &budget(expected_work - 1),
                        &cancellation,
                    )
                    .expect_err("one unit below the declared maximum is rejected"),
                PaletteError::Core(Error::BudgetExceeded(BudgetKind::WorkUnits))
            );
        }
    }

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    for (palette, _) in modes {
        assert_eq!(
            palette
                .resolve(LinearRgb::BLACK, &budget(0), &cancelled)
                .expect_err("cancellation wins over a zero work budget"),
            PaletteError::Core(Error::Cancelled)
        );
    }

    let last_index =
        f64::from(u32::try_from(MAX_GRADIENT_STOPS - 1).expect("maximum stop index fits in u32"));
    let maximum_stops: Vec<_> = (0..MAX_GRADIENT_STOPS)
        .map(|index| {
            GradientStop::new(
                f64::from(u32::try_from(index).expect("stop index fits in u32")) / last_index,
                LinearRgb::BLACK,
            )
            .expect("maximum-size gradient stop is valid")
        })
        .collect();
    let maximum_encoded_gradient = palette(
        PaletteDefinition::Gradient(&maximum_stops),
        PaletteDistanceSpace::EncodedSrgb,
    );
    let maximum_work =
        171 * 3 * u64::try_from(MAX_GRADIENT_STOPS - 1).expect("segment count fits in u64");
    assert_eq!(
        maximum_encoded_gradient.resolution_work_units(),
        maximum_work
    );
    assert_eq!(maximum_work, 65_151);
    assert!(maximum_work <= MAX_PALETTE_RESOLUTION_WORK_UNITS);

    let target = [LinearRgb::BLACK];
    let coverage = [255];
    assert_eq!(
        fit_color_patch(
            &target,
            &coverage,
            &original,
            ColorFitStrategy::TwoColorLeastSquares,
            &budget(0),
            &cancelled,
        )
        .expect_err("fit cancellation is returned before work"),
        ColorFitError::Core(Error::Cancelled)
    );
}


#[test]
fn palette_pair_budget_allows_two_individually_bounded_gradient_resolutions() {
    let stop_count = 65;
    let last_index = f64::from(u32::try_from(stop_count - 1).expect("stop index fits in u32"));
    let stops: Vec<_> = (0..stop_count)
        .map(|index| {
            GradientStop::new(
                f64::from(u32::try_from(index).expect("stop index fits in u32")) / last_index,
                LinearRgb::BLACK,
            )
            .expect("valid gradient stop")
        })
        .collect();
    let gradient = palette(
        PaletteDefinition::Gradient(&stops),
        PaletteDistanceSpace::EncodedSrgb,
    );
    let pair_work = gradient.resolution_work_units() * 2;
    assert_eq!(gradient.resolution_work_units(), 32_832);
    assert_eq!(pair_work, 65_664);
    assert!(pair_work > MAX_PALETTE_RESOLUTION_WORK_UNITS);
    assert!(pair_work <= MAX_PALETTE_PAIR_RESOLUTION_WORK_UNITS);

    let cancellation = CancellationToken::new();
    let pair = gradient
        .resolve_pair(
            LinearRgb::BLACK,
            LinearRgb::WHITE,
            &budget(pair_work),
            &cancellation,
        )
        .expect("the pair hard limit permits both individually bounded resolutions");
    assert_eq!(pair.foreground().color(), LinearRgb::BLACK);
    assert_eq!(pair.background().color(), LinearRgb::BLACK);
    assert_eq!(
        gradient
            .resolve_pair(
                LinearRgb::BLACK,
                LinearRgb::WHITE,
                &budget(pair_work - 1),
                &cancellation,
            )
            .expect_err("pair work is preflighted against the caller budget"),
        PaletteError::Core(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
}
#[test]
fn fixed_background_fit_preflights_encoded_palette_resolution_work() {
    let stops = [
        GradientStop::new(0.0, LinearRgb::BLACK).expect("valid start"),
        GradientStop::new(1.0, LinearRgb::WHITE).expect("valid end"),
    ];
    let gradient = palette(
        PaletteDefinition::Gradient(&stops),
        PaletteDistanceSpace::EncodedSrgb,
    );
    let strategy = ColorFitStrategy::FixedBackground(LinearRgb::BLACK);
    let estimate = estimate_color_fit_work(1, &gradient, strategy).expect("work estimate");
    assert_eq!(estimate, 3 * 3 + gradient.resolution_work_units());
    let cancellation = CancellationToken::new();
    let target = [LinearRgb::BLACK];
    let coverage = [255];
    assert_eq!(
        fit_color_patch(
            &target,
            &coverage,
            &gradient,
            strategy,
            &budget(estimate - 1),
            &cancellation,
        )
        .expect_err("fixed-background fitting charges its palette resolution"),
        ColorFitError::Core(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    let fit = fit_color_patch(
        &target,
        &coverage,
        &gradient,
        strategy,
        &budget(estimate),
        &cancellation,
    )
    .expect("the declared maximum fit work is sufficient");
    assert_eq!(fit.work_units(), estimate);
}

#[test]
fn empty_palette_and_palette_storage_budget_fail_before_resolution() {
    let cancellation = CancellationToken::new();
    let empty: [LinearRgb; 0] = [];
    assert_eq!(
        Palette::new(
            PaletteDefinition::Fixed(&empty),
            PaletteDistanceSpace::LinearRgb,
            &budget(LARGE_BUDGET),
            &cancellation,
        )
        .expect_err("empty fixed palette is invalid"),
        PaletteError::InvalidDefinition
    );
    let too_many = vec![LinearRgb::BLACK; MAX_PALETTE_COLORS + 1];
    assert_eq!(
        Palette::new(
            PaletteDefinition::Fixed(&too_many),
            PaletteDistanceSpace::LinearRgb,
            &budget(LARGE_BUDGET),
            &cancellation,
        )
        .expect_err("fixed palette hard count is enforced"),
        PaletteError::InvalidDefinition
    );

    let colors = [LinearRgb::BLACK, LinearRgb::WHITE];
    let too_small = Budget::new(LARGE_BUDGET, 1, LARGE_BUDGET);
    assert_eq!(
        Palette::new(
            PaletteDefinition::Fixed(&colors),
            PaletteDistanceSpace::LinearRgb,
            &too_small,
            &cancellation,
        )
        .expect_err("palette copies are budgeted"),
        PaletteError::Core(Error::BudgetExceeded(BudgetKind::RasterBytes))
    );
}

#[test]
fn two_color_fit_reconstructs_both_polarities_with_candidate_specific_colors() {
    let background = color(0.1, 0.2, 0.3);
    let foreground = color(0.9, 0.8, 0.7);
    let coverage = [0, 85, 170, 255];
    let target = coverage.map(|mask| {
        let mask = f64::from(mask) / 255.0;
        color(
            background.red() + (foreground.red() - background.red()) * mask,
            background.green() + (foreground.green() - background.green()) * mask,
            background.blue() + (foreground.blue() - background.blue()) * mask,
        )
    });
    let original = palette(
        PaletteDefinition::Original,
        PaletteDistanceSpace::LinearRgb,
    );
    let cancellation = CancellationToken::new();
    let fit = fit_color_patch(
        &target,
        &coverage,
        &original,
        ColorFitStrategy::TwoColorLeastSquares,
        &budget(10_000),
        &cancellation,
    )
    .expect("full rank mask has a finite joint fit");
    close(fit.foreground().color().red(), foreground.red(), 1.0e-10);
    close(fit.foreground().color().green(), foreground.green(), 1.0e-10);
    close(fit.background().color().red(), background.red(), 1.0e-10);
    close(fit.background().color().green(), background.green(), 1.0e-10);
    assert!(fit.mean_squared_error() < 1.0e-20);

    let light_on_dark = [LinearRgb::BLACK, LinearRgb::WHITE];
    let dark_on_light = [LinearRgb::WHITE, LinearRgb::BLACK];
    let binary_mask = [0, 255];
    let light_fit = fit_color_patch(
        &light_on_dark,
        &binary_mask,
        &original,
        ColorFitStrategy::TwoColorLeastSquares,
        &budget(1_000),
        &cancellation,
    )
    .expect("light foreground polarity fits");
    let dark_fit = fit_color_patch(
        &dark_on_light,
        &binary_mask,
        &original,
        ColorFitStrategy::TwoColorLeastSquares,
        &budget(1_000),
        &cancellation,
    )
    .expect("dark foreground polarity fits");
    assert_eq!(light_fit.foreground().color(), LinearRgb::WHITE);
    assert_eq!(light_fit.background().color(), LinearRgb::BLACK);
    assert_eq!(dark_fit.foreground().color(), LinearRgb::BLACK);
    assert_eq!(dark_fit.background().color(), LinearRgb::WHITE);
    assert_eq!(light_fit.mean_squared_error(), 0.0);
    assert_eq!(dark_fit.mean_squared_error(), 0.0);
}

#[test]
fn fixed_background_fit_clamps_and_preserves_the_requested_background() {
    let background = color(0.2, 0.2, 0.2);
    let target = [color(0.0, 0.0, 0.0), color(0.9, 0.6, 0.3)];
    let coverage = [0, 255];
    let original = palette(
        PaletteDefinition::Original,
        PaletteDistanceSpace::LinearRgb,
    );
    let cancellation = CancellationToken::new();
    let fit = fit_color_patch(
        &target,
        &coverage,
        &original,
        ColorFitStrategy::FixedBackground(background),
        &budget(1_000),
        &cancellation,
    )
    .expect("fixed-background fit is bounded");
    assert_eq!(fit.background().color(), background);
    assert_eq!(fit.foreground().color(), color(0.9, 0.6, 0.3));
    assert!(fit.mean_squared_error() >= 0.0);
    let barely_inked = fit_color_patch(
        &[LinearRgb::WHITE],
        &[1],
        &original,
        ColorFitStrategy::FixedBackground(LinearRgb::BLACK),
        &budget(1_000),
        &cancellation,
    )
    .expect("fixed-background foreground is clamped to the color range");
    assert_eq!(barely_inked.foreground().color(), LinearRgb::WHITE);
    close(
        barely_inked.mean_squared_error(),
        (254.0_f64 / 255.0).powi(2),
        1.0e-12,
    );

}

#[test]
fn zero_full_constant_and_near_degenerate_masks_are_finite_and_repeatable() {
    let target = [color(0.1, 0.4, 0.8), color(0.9, 0.6, 0.2)];
    let original = palette(
        PaletteDefinition::Original,
        PaletteDistanceSpace::LinearRgb,
    );
    let cancellation = CancellationToken::new();

    for mask in [[0, 0], [255, 255], [128, 128]] {
        let first = fit_color_patch(
            &target,
            &mask,
            &original,
            ColorFitStrategy::TwoColorLeastSquares,
            &budget(1_000),
            &cancellation,
        )
        .expect("singular masks use the equal-color mean solution");
        let second = fit_color_patch(
            &target,
            &mask,
            &original,
            ColorFitStrategy::TwoColorLeastSquares,
            &budget(1_000),
            &cancellation,
        )
        .expect("repeat fit is deterministic");
        assert_eq!(first, second);
        assert_eq!(first.foreground().color(), first.background().color());
        assert!(first.mean_squared_error().is_finite());
        assert!((0.0..=1.0).contains(&first.foreground().color().red()));
    }

    let near_degenerate = [127, 128];
    let near_first = fit_color_patch(
        &target,
        &near_degenerate,
        &original,
        ColorFitStrategy::TwoColorLeastSquares,
        &budget(1_000),
        &cancellation,
    )
    .expect("adjacent coverage values remain numerically stable");
    let near_second = fit_color_patch(
        &target,
        &near_degenerate,
        &original,
        ColorFitStrategy::TwoColorLeastSquares,
        &budget(1_000),
        &cancellation,
    )
    .expect("near-degenerate repeat is deterministic");
    assert_eq!(near_first, near_second);
    assert!(near_first.mean_squared_error().is_finite());
    for channel in [
        near_first.foreground().color().red(),
        near_first.foreground().color().green(),
        near_first.foreground().color().blue(),
        near_first.background().color().red(),
        near_first.background().color().green(),
        near_first.background().color().blue(),
    ] {
        assert!((0.0..=1.0).contains(&channel));
    }
}

#[test]
fn finite_palette_pair_search_scores_the_actual_allowed_pair() {
    let colors = [LinearRgb::BLACK, LinearRgb::WHITE];
    let fixed = palette(
        PaletteDefinition::Fixed(&colors),
        PaletteDistanceSpace::LinearRgb,
    );
    let target = [color(0.1, 0.1, 0.1), color(0.9, 0.9, 0.9)];
    let mask = [0, 255];
    let cancellation = CancellationToken::new();
    let fit = fit_color_patch(
        &target,
        &mask,
        &fixed,
        ColorFitStrategy::TwoColorLeastSquares,
        &budget(100_000),
        &cancellation,
    )
    .expect("finite palette pair search is bounded");
    assert_eq!(fit.foreground().color(), LinearRgb::WHITE);
    assert_eq!(fit.foreground().index(), Some(1));
    assert_eq!(fit.background().color(), LinearRgb::BLACK);
    assert_eq!(fit.background().index(), Some(0));
    close(fit.mean_squared_error(), 0.01, 1.0e-12);
}

#[test]
fn gradient_fit_returns_colors_on_the_gradient_and_budget_preflight_is_explicit() {
    let stops = [
        GradientStop::new(0.0, LinearRgb::BLACK).expect("valid start"),
        GradientStop::new(1.0, LinearRgb::WHITE).expect("valid end"),
    ];
    let gradient = palette(
        PaletteDefinition::Gradient(&stops),
        PaletteDistanceSpace::LinearRgb,
    );
    let target = [color(0.1, 0.2, 0.3), color(0.8, 0.7, 0.6)];
    let mask = [0, 255];
    let cancellation = CancellationToken::new();
    let fit = fit_color_patch(
        &target,
        &mask,
        &gradient,
        ColorFitStrategy::TwoColorLeastSquares,
        &budget(100_000),
        &cancellation,
    )
    .expect("gradient pair is fit against the same glyph mask");
    assert!(fit.foreground().gradient_position().is_some());
    assert!(fit.background().gradient_position().is_some());
    assert!(fit.mean_squared_error().is_finite());

    let ansi256 = palette(
        PaletteDefinition::Ansi256,
        PaletteDistanceSpace::LinearRgb,
    );
    let estimate = estimate_color_fit_work(
        2,
        &ansi256,
        ColorFitStrategy::TwoColorLeastSquares,
    )
    .expect("checked work estimate");
    assert_eq!(estimate, 65_537 * 6);
    let error = fit_color_patch(
        &target,
        &mask,
        &ansi256,
        ColorFitStrategy::TwoColorLeastSquares,
        &budget(100_000),
        &cancellation,
    )
    .expect_err("fit rejects work above the explicit budget before searching pairs");
    assert_eq!(
        error,
        ColorFitError::Core(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
}

#[test]
fn invalid_color_fit_patch_is_rejected_before_work() {
    let original = palette(
        PaletteDefinition::Original,
        PaletteDistanceSpace::LinearRgb,
    );
    let cancellation = CancellationToken::new();
    assert_eq!(
        fit_color_patch(
            &[],
            &[],
            &original,
            ColorFitStrategy::TwoColorLeastSquares,
            &budget(0),
            &cancellation,
        )
        .expect_err("empty patch is invalid"),
        ColorFitError::InvalidPatch
    );
}
