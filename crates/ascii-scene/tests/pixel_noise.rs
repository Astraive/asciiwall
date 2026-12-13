use ascii_core::{Budget, BudgetKind, Error, GridSize, MalformedReason};
use ascii_scene::{
    CharCell, CharFrame, NOISE_STEPS_PER_SECOND, PIXEL_NOISE_DESCRIPTOR, PIXEL_NOISE_PRESETS,
    PixelNoiseConfig, apply_pixel_noise, noise_step, screenshot_noise,
};

const BIG: Budget = Budget::new(u64::MAX, u64::MAX, u64::MAX);

fn fixture(columns: u32, rows: u32) -> CharFrame {
    let grid = GridSize::new(columns, rows);
    let cells = (0..grid.cell_count())
        .map(|index| match index % 4 {
            0 => CharCell::BLANK,
            1 => CharCell {
                ch: 'x',
                fg: [0, 255, 128, 255],
                bg: [255, 0, 3, 255],
            },
            _ => CharCell {
                ch: '#',
                fg: [10, 20, 30, 200],
                bg: [0, 0, 0, 0],
            },
        })
        .collect();
    CharFrame::try_new(grid, cells).unwrap()
}

fn cfg(strength: f64, seed: u32) -> PixelNoiseConfig {
    PixelNoiseConfig::parse(true, strength, seed).unwrap()
}

#[test]
fn zero_strength_and_disabled_are_exact_identity() {
    for (c, r) in [(4, 4), (240, 68)] {
        let input = fixture(c, r);
        for config in [
            cfg(0.0, 1),
            PixelNoiseConfig::parse(false, 0.5, 1).unwrap(),
            PixelNoiseConfig::from_preset("off", 9).unwrap(),
        ] {
            assert!(config.is_identity());
            assert_eq!(config.resource_bytes(input.grid().cell_count()), 0);
            let out = apply_pixel_noise(&input, config, 12_345, false, Budget::new(0, 0, 0));
            assert_eq!(out.unwrap(), input);
        }
    }
}

#[test]
fn fixed_seed_and_time_reproduce_and_differ_across_seed_and_time() {
    let input = fixture(240, 68);
    let config = cfg(0.05, 42);
    let a = apply_pixel_noise(&input, config, 1000, false, BIG).unwrap();
    for _ in 0..600 {
        let b = apply_pixel_noise(&input, config, 1000, false, BIG).unwrap();
        assert_eq!(b.content_hash(), a.content_hash());
        assert_eq!(b.grid(), input.grid());
    }
    assert_ne!(a, input);
    let other_seed = apply_pixel_noise(&input, cfg(0.05, 43), 1000, false, BIG).unwrap();
    let other_time = apply_pixel_noise(&input, config, 2000, false, BIG).unwrap();
    assert_ne!(a.content_hash(), other_seed.content_hash());
    assert_ne!(a.content_hash(), other_time.content_hash());
}

#[test]
fn noise_is_bounded_clamped_and_preserves_glyph_alpha_and_transparent_bg() {
    let input = fixture(4, 4);
    for step in 0..600_u64 {
        let out = apply_pixel_noise(&input, cfg(0.5, 5), step * 33, false, BIG).unwrap();
        for (src, got) in input.cells().iter().zip(out.cells()) {
            assert_eq!(got.ch, src.ch);
            assert_eq!(got.fg[3], src.fg[3]);
            assert_eq!(got.bg[3], src.bg[3]);
            if src.bg[3] == 0 {
                assert_eq!(got.bg, src.bg, "transparent background untouched");
            }
            if src == &CharCell::BLANK {
                assert_eq!(got, src);
            }
            for c in 0..3 {
                assert!(i32::from(got.fg[c]).abs_diff(i32::from(src.fg[c])) <= 128);
                assert!(i32::from(got.bg[c]).abs_diff(i32::from(src.bg[c])) <= 128);
            }
        }
    }
}

#[test]
fn frame_rate_independent_and_reduced_motion_pins_step() {
    assert_eq!(noise_step(1000, false), NOISE_STEPS_PER_SECOND);
    assert_eq!(noise_step(999, false), 29);
    assert!(noise_step(u64::MAX, false) > 0);
    assert_eq!(noise_step(5000, true), 0);
    let input = fixture(8, 8);
    let config = cfg(0.2, 3);
    let a = apply_pixel_noise(&input, config, 100, true, BIG).unwrap();
    let b = apply_pixel_noise(&input, config, 90_000, true, BIG).unwrap();
    assert_eq!(a, b, "reduced motion is a static grain");
    // Same step at different sub-step times gives the same cells.
    let c = apply_pixel_noise(&input, config, 1000, false, BIG).unwrap();
    let d = apply_pixel_noise(&input, config, 1010, false, BIG).unwrap();
    assert_eq!(c, d);
}

#[test]
fn invalid_configurations_are_rejected() {
    for strength in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        -0.001,
        0.501,
        1.0,
    ] {
        assert_eq!(
            PixelNoiseConfig::parse(true, strength, 1),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration))
        );
    }
    assert!(PixelNoiseConfig::parse(true, 0.5, 1).is_ok());
    assert!(PixelNoiseConfig::from_preset("nope", 1).is_none());
}

#[test]
fn budget_is_enforced_before_allocation() {
    let input = fixture(240, 68);
    let config = cfg(0.5, 1);
    let need = config.resource_bytes(input.grid().cell_count());
    assert_eq!(need, 240 * 68 * 12);
    assert_eq!(
        apply_pixel_noise(
            &input,
            config,
            0,
            false,
            Budget::new(need - 1, u64::MAX, u64::MAX)
        ),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    assert!(apply_pixel_noise(&input, config, 0, false, Budget::new(need, 0, 0)).is_ok());
}

#[test]
fn grid_and_seed_changes_never_reference_stale_state() {
    let config = cfg(0.1, 8);
    for (c, r) in [(1, 1), (4, 4), (7, 3), (240, 68)] {
        let input = fixture(c, r);
        let out = apply_pixel_noise(&input, config, 777, false, BIG).unwrap();
        assert_eq!(out.grid(), input.grid());
        assert_eq!(out.cells().len(), input.cells().len());
        // Stateless: recomputing after other grids yields identical output.
        assert_eq!(
            out,
            apply_pixel_noise(&input, config, 777, false, BIG).unwrap()
        );
    }
}

#[test]
fn screenshot_policy_disables_noise_unless_requested_and_records_seed_time() {
    let input = fixture(4, 4);
    let config = cfg(0.05, 77);
    let off = screenshot_noise(config, false, 4000);
    assert!(off.record.is_none() && off.config.is_identity());
    assert_eq!(
        apply_pixel_noise(&input, off.config, 4000, false, BIG).unwrap(),
        input
    );
    let on = screenshot_noise(config, true, 4000);
    let record = on.record.unwrap();
    assert_eq!(
        (record.seed, record.time_ms, record.strength_milli),
        (77, 4000, 50)
    );
    assert_ne!(
        apply_pixel_noise(&input, on.config, record.time_ms, false, BIG).unwrap(),
        input
    );
    // A request on an identity config records nothing.
    assert!(screenshot_noise(cfg(0.0, 1), true, 0).record.is_none());
}

#[test]
fn descriptor_and_presets_are_consistent() {
    let d = PIXEL_NOISE_DESCRIPTOR;
    assert_eq!(
        (d.strength_min, d.strength_max, d.default_strength),
        (0.0, 0.5, 0.0)
    );
    assert!(!d.allocates_history && !d.allocates_offscreen_target && !d.is_graph_node);
    assert!(d.screenshots_disable_by_default);
    assert!(
        PixelNoiseConfig::from_preset("off", 1)
            .unwrap()
            .is_identity()
    );
    let subtle = PixelNoiseConfig::from_preset("subtle-grain", 1).unwrap();
    assert_eq!(subtle.strength_milli(), 50);
    for preset in PIXEL_NOISE_PRESETS {
        assert!(PixelNoiseConfig::from_preset(preset.id, 1).is_some());
        assert!(!preset.tooltip.is_empty());
    }
}
