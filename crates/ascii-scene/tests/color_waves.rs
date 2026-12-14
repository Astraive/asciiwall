use ascii_core::{Budget, BudgetKind, Error, GridSize, MalformedReason};
use ascii_scene::{
    COLOR_WAVES_DESCRIPTOR, COLOR_WAVES_PRESETS, CharCell, CharFrame, ColorWavesConfig,
    MAX_PALETTE_COLORS, apply_color_waves,
};

const BIG: Budget = Budget::new(u64::MAX, u64::MAX, u64::MAX);
const PALETTE: [&str; 3] = ["#ff0000ff", "#00ff00ff", "#0000ffff"];

fn fixture(columns: u32, rows: u32) -> CharFrame {
    let grid = GridSize::new(columns, rows);
    let cells = (0..grid.cell_count())
        .map(|index| {
            if index % 4 == 0 {
                CharCell::BLANK
            } else {
                let i = u8::try_from(index % 251).unwrap();
                CharCell {
                    ch: if index % 2 == 0 { 'A' } else { '#' },
                    fg: [i, 255 - i, 40, 200],
                    bg: [1, 2, 3, 255],
                }
            }
        })
        .collect();
    CharFrame::try_new(grid, cells).unwrap()
}

fn cfg(amplitude: f64, frequency: f64, speed: f64, seed: u32) -> ColorWavesConfig {
    ColorWavesConfig::parse(amplitude, frequency, speed, &PALETTE, seed).unwrap()
}

fn hash(frame: &CharFrame) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for cell in frame.cells() {
        for byte in u32::from(cell.ch)
            .to_le_bytes()
            .iter()
            .chain(&cell.fg)
            .chain(&cell.bg)
        {
            h = (h ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

fn glyphs(frame: &CharFrame) -> Vec<char> {
    frame.cells().iter().map(|c| c.ch).collect()
}

#[test]
fn amplitude_zero_is_exact_identity_without_budget() {
    for (c, r) in [(4, 4), (240, 68)] {
        let input = fixture(c, r);
        let config = cfg(0.0, 20.0, 10.0, 7);
        assert!(config.is_identity());
        assert_eq!(config.resource_bytes(input.grid().cell_count()), 0);
        let tiny = Budget::new(0, 0, 0);
        for t in [0, 1234, u64::MAX] {
            assert_eq!(
                apply_color_waves(&input, &config, t, false, tiny).unwrap(),
                input
            );
        }
    }
}

#[test]
fn speed_zero_is_stable_and_equal_times_match_across_frame_rates() {
    let input = fixture(240, 68);
    let still = cfg(0.5, 3.0, 0.0, 1);
    let first = apply_color_waves(&input, &still, 0, false, BIG).unwrap();
    for t in [17, 1000, 987_654] {
        assert_eq!(
            apply_color_waves(&input, &still, t, false, BIG).unwrap(),
            first
        );
    }
    let moving = cfg(0.5, 3.0, 0.5, 1);
    // Frame N of an F-FPS timeline sits at N * 1000 / F ms: 2 s is frame 40/60/120.
    let at = |frame: u64, fps: u64| {
        apply_color_waves(&input, &moving, frame * 1000 / fps, false, BIG).unwrap()
    };
    assert_eq!(at(40, 20), at(60, 30));
    assert_eq!(at(60, 30), at(120, 60));
    assert_ne!(
        at(40, 20),
        apply_color_waves(&input, &moving, 500, false, BIG).unwrap()
    );
}

#[test]
fn glyphs_alpha_background_and_blanks_are_preserved() {
    for (c, r) in [(4, 4), (240, 68)] {
        let input = fixture(c, r);
        let out = apply_color_waves(&input, &cfg(1.0, 20.0, 10.0, 9), 4321, false, BIG).unwrap();
        assert_eq!(out.grid(), input.grid());
        assert_eq!(glyphs(&out), glyphs(&input));
        for (a, b) in input.cells().iter().zip(out.cells()) {
            assert_eq!(a.bg, b.bg);
            assert_eq!(a.fg[3], b.fg[3]);
            if *a == CharCell::BLANK {
                assert_eq!(a, b);
            }
        }
    }
}

#[test]
fn reproducible_over_600_steps_and_seed_changes_output() {
    for (c, r) in [(4, 4), (240, 68)] {
        let input = fixture(c, r);
        let a = cfg(0.4, 2.0, 1.0, 11);
        let b = cfg(0.4, 2.0, 1.0, 12);
        let mut differs = false;
        for step in 0..600_u64 {
            let t = step * 16;
            let one = apply_color_waves(&input, &a, t, false, BIG).unwrap();
            let two = apply_color_waves(&input, &a, t, false, BIG).unwrap();
            assert_eq!(hash(&one), hash(&two));
            differs |= hash(&one) != hash(&apply_color_waves(&input, &b, t, false, BIG).unwrap());
        }
        assert!(differs, "an independent seed must change the colors");
    }
}

#[test]
fn pinned_golden_hash_for_4x4() {
    let out = apply_color_waves(&fixture(4, 4), &cfg(0.5, 1.0, 0.5, 42), 1500, false, BIG).unwrap();
    assert_eq!(hash(&out), GOLDEN_4X4, "got {:#x}", hash(&out));
}
const GOLDEN_4X4: u64 = 0x2645_679f_02a3_3563;

#[test]
fn reduced_motion_freezes_time_without_changing_seed_or_palette() {
    let input = fixture(240, 68);
    let config = cfg(0.5, 3.0, 5.0, 3);
    let frozen = apply_color_waves(&input, &config, 0, true, BIG).unwrap();
    assert_eq!(
        apply_color_waves(&input, &config, 99_999, true, BIG).unwrap(),
        frozen
    );
    assert_eq!(
        frozen,
        apply_color_waves(&input, &config, 0, false, BIG).unwrap()
    );
    assert_eq!(config.seed(), 3);
    assert_eq!(config.palette().len(), 3);
}

#[test]
fn gentle_preset_never_makes_large_color_jumps() {
    let input = fixture(240, 68);
    let gentle = ColorWavesConfig::from_preset("gentle", &PALETTE, 5).unwrap();
    let mut previous = apply_color_waves(&input, &gentle, 0, false, BIG).unwrap();
    for step in 1..600_u64 {
        let next = apply_color_waves(&input, &gentle, step * 16, false, BIG).unwrap();
        for ((a, b), src) in previous.cells().iter().zip(next.cells()).zip(input.cells()) {
            for ch in 0..3 {
                // Weight is at most 0.1: total deviation from the source stays under 10% + rounding.
                assert!(i32::from(b.fg[ch]).abs_diff(i32::from(src.fg[ch])) <= 27);
                assert!(i32::from(b.fg[ch]).abs_diff(i32::from(a.fg[ch])) <= 27);
            }
        }
        previous = next;
    }
}

#[test]
fn boundaries_are_accepted_and_invalid_values_rejected() {
    for (a, f, s) in [(0.0, 0.0, 0.0), (1.0, 20.0, 10.0)] {
        let config = ColorWavesConfig::parse(a, f, s, &PALETTE, 0).unwrap();
        let out = apply_color_waves(&fixture(4, 4), &config, u64::MAX, false, BIG).unwrap();
        assert_eq!(out.cells().len(), 16);
    }
    let bad: [(f64, f64, f64); 9] = [
        (-0.01, 1.0, 0.5),
        (1.01, 1.0, 0.5),
        (f64::NAN, 1.0, 0.5),
        (0.1, -1.0, 0.5),
        (0.1, 20.01, 0.5),
        (0.1, f64::INFINITY, 0.5),
        (0.1, 1.0, 10.01),
        (0.1, 1.0, f64::NAN),
        (0.1, 1.0, -0.1),
    ];
    for (a, f, s) in bad {
        assert_eq!(
            ColorWavesConfig::parse(a, f, s, &PALETTE, 0),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration))
        );
    }
    let too_many = vec!["#ffffffff"; MAX_PALETTE_COLORS + 1];
    assert!(ColorWavesConfig::parse(0.1, 1.0, 0.5, &[], 0).is_err());
    assert!(ColorWavesConfig::parse(0.1, 1.0, 0.5, &too_many, 0).is_err());
    assert!(ColorWavesConfig::parse(0.1, 1.0, 0.5, &["red"], 0).is_err());
    assert!(ColorWavesConfig::parse(0.1, 1.0, 0.5, &["#12345"], 0).is_err());
    assert!(
        ColorWavesConfig::parse(0.1, 1.0, 0.5, &vec!["#ffffffff"; MAX_PALETTE_COLORS], 0).is_ok()
    );
}

#[test]
fn budget_is_enforced_before_allocation_for_active_configs_only() {
    let input = fixture(240, 68);
    let cells = input.grid().cell_count();
    let config = cfg(0.5, 1.0, 0.5, 0);
    assert_eq!(config.resource_bytes(cells), cells * 12);
    let exact = Budget::new(config.resource_bytes(cells), u64::MAX, u64::MAX);
    assert!(apply_color_waves(&input, &config, 0, false, exact).is_ok());
    let short = Budget::new(config.resource_bytes(cells) - 1, u64::MAX, u64::MAX);
    assert_eq!(
        apply_color_waves(&input, &config, 0, false, short),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
}

#[test]
fn descriptor_and_presets_are_consistent() {
    assert!(!std::hint::black_box(COLOR_WAVES_DESCRIPTOR).is_pixel_filter);
    assert!(!std::hint::black_box(COLOR_WAVES_DESCRIPTOR).allocates_history);
    assert!(!std::hint::black_box(COLOR_WAVES_DESCRIPTOR).allocates_offscreen_target);
    assert_eq!(COLOR_WAVES_DESCRIPTOR.amplitude_default, 0.0);
    let ids: Vec<_> = COLOR_WAVES_PRESETS.iter().map(|p| p.id).collect();
    assert_eq!(ids, ["identity", "gentle", "reduced-motion"]);
    assert!(
        ColorWavesConfig::from_preset("identity", &PALETTE, 0)
            .unwrap()
            .is_identity()
    );
    assert!(ColorWavesConfig::from_preset("nope", &PALETTE, 0).is_none());
    let gentle = ColorWavesConfig::from_preset("gentle", &PALETTE, 0).unwrap();
    assert_eq!(
        (
            gentle.amplitude_q8(),
            gentle.frequency_milli(),
            gentle.speed_milli()
        ),
        (26, 1000, 250)
    );
    for p in COLOR_WAVES_PRESETS {
        assert!(!p.tooltip.is_empty());
    }
}
