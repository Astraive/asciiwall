use std::mem::size_of;

use ascii_convert::{
    AdjustmentError, AdjustmentSettings, EdgeSettings, LinearRgb, apply_adjustments,
};
use ascii_core::{Budget, BudgetKind, CancellationToken, Error};
use sha2::{Digest, Sha256};

fn rgb(r: f64, g: f64, b: f64) -> LinearRgb {
    LinearRgb::new(r, g, b).unwrap()
}

fn run(samples: &[LinearRgb], width: usize, settings: AdjustmentSettings) -> Vec<LinearRgb> {
    apply_adjustments(
        samples,
        width,
        samples.len() / width,
        settings,
        &Budget::new(u64::MAX, u64::MAX, u64::MAX),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
}

#[test]
fn exposure_clamps_before_contrast_gamma_and_saturation() {
    // Synthetic fitted linear RGB; deliberately overexposes red before reducing contrast.
    let input = [rgb(0.8, 0.4, 0.1)];
    let settings = AdjustmentSettings {
        exposure: 1.0,
        contrast: 0.5,
        gamma: 2.0,
        saturation: 0.0,
        edge: None,
    };
    let output = run(&input, 1, settings)[0];
    let expected = 0.2126 * 0.75_f64.sqrt() + 0.7152 * 0.65_f64.sqrt() + 0.0722 * 0.35_f64.sqrt();
    close(output.red(), expected);
    close(output.green(), expected);
    close(output.blue(), expected);
}

#[test]
fn zero_edge_gain_is_exact_baseline_and_needs_no_edge_work_budget() {
    let input = [rgb(0.123456789, 0.3, 0.8), rgb(0.9, 0.2, 0.01)];
    let settings = AdjustmentSettings {
        edge: Some(EdgeSettings { gain: 0.0 }),
        ..AdjustmentSettings::default()
    };
    let budget = Budget::new(0, (2 * input.len() * size_of::<LinearRgb>()) as u64, 2);
    assert_eq!(
        apply_adjustments(&input, 2, 1, settings, &budget, &CancellationToken::new()),
        Ok(input.to_vec())
    );
    let nonidentity = AdjustmentSettings {
        gamma: 2.0,
        ..settings
    };
    assert_eq!(
        run(&input, 2, nonidentity),
        run(
            &input,
            2,
            AdjustmentSettings {
                edge: None,
                ..nonidentity
            }
        )
    );
}

#[test]
fn edge_bounds_thin_line_compares_radius_one_halo_to_baseline() {
    // Self-generated 3x1 linear-light grayscale line; no external media or decoder.
    let input = [
        rgb(0.25, 0.25, 0.25),
        rgb(0.75, 0.75, 0.75),
        rgb(0.25, 0.25, 0.25),
    ];
    let baseline = run(&input, 3, AdjustmentSettings::default());
    for gain in [0.0, 0.5, 1.0] {
        let settings = AdjustmentSettings {
            edge: Some(EdgeSettings { gain }),
            ..AdjustmentSettings::default()
        };
        let output = run(&input, 3, settings);
        close(output[0].red(), 0.25 - gain / 6.0);
        close(output[1].red(), (0.75 + gain / 3.0).min(1.0));
        close(output[2].red(), output[0].red());
        assert!(
            output
                .iter()
                .all(|pixel| (0.0..=1.0).contains(&pixel.red()))
        );
        if gain == 0.0 {
            assert_eq!(output, baseline);
        }
    }
    let fixture = b"linear-rgb-gray-3x1:0.25,0.75,0.25;edge-gains:0,0.5,1;clamp-border";
    println!("fixture/settings sha256: {:x}", Sha256::digest(fixture));
}

#[test]
fn invalid_settings_and_budget_fail_without_preventing_recovery() {
    let input = [rgb(0.2, 0.4, 0.6)];
    let token = CancellationToken::new();
    let budget = Budget::new(0, u64::MAX, u64::MAX);
    for settings in [
        AdjustmentSettings {
            contrast: f64::NAN,
            ..AdjustmentSettings::default()
        },
        AdjustmentSettings {
            gamma: 0.0,
            ..AdjustmentSettings::default()
        },
        AdjustmentSettings {
            saturation: f64::INFINITY,
            ..AdjustmentSettings::default()
        },
        AdjustmentSettings {
            edge: Some(EdgeSettings { gain: 1.01 }),
            ..AdjustmentSettings::default()
        },
    ] {
        assert_eq!(
            apply_adjustments(&input, 1, 1, settings, &budget, &token),
            Err(AdjustmentError::InvalidSettings)
        );
    }
    let insufficient = Budget::new(0, (2 * size_of::<LinearRgb>() - 1) as u64, u64::MAX);
    assert_eq!(
        apply_adjustments(
            &input,
            1,
            1,
            AdjustmentSettings::default(),
            &insufficient,
            &token
        ),
        Err(AdjustmentError::Operation(Error::BudgetExceeded(
            BudgetKind::RasterBytes
        )))
    );
    assert_eq!(
        apply_adjustments(&input, 1, 1, AdjustmentSettings::default(), &budget, &token),
        Ok(input.to_vec())
    );
}
