use std::collections::BTreeSet;

use ascii_core::{Budget, BudgetKind, Error, GridSize, MalformedReason};
use ascii_scene::{
    CharCell, CharFrame, GLITCH_DESCRIPTOR, GLITCH_GLYPHS, GLITCH_PRESETS, GlitchConfig,
    MAX_AFFECTED_CELLS, MAX_DISPLACEMENT_CELLS, active_burst, apply_glitch, burst_for_slot,
    burst_len_ms,
};

const BIG: Budget = Budget::new(u64::MAX, u64::MAX, u64::MAX);

fn fixture(columns: u32, rows: u32) -> CharFrame {
    let grid = GridSize::new(columns, rows);
    let cells = (0..grid.cell_count())
        .map(|index| {
            if index % 5 == 0 {
                CharCell::BLANK
            } else {
                let i = u8::try_from(index % 251).unwrap();
                CharCell {
                    ch: char::from(b'a' + u8::try_from(index % 26).unwrap()),
                    fg: [i, 9, 200, 255],
                    bg: [1, 2, 3, 255],
                }
            }
        })
        .collect();
    CharFrame::try_new(grid, cells).unwrap()
}

fn cfg(strength: f64, interval: u32, seed: u32) -> GlitchConfig {
    GlitchConfig::parse(true, strength, interval, seed).unwrap()
}

#[test]
fn schedule_is_identical_at_20_30_60_fps_and_does_not_grow() {
    for interval in [100, 3000, 60_000] {
        let config = cfg(0.5, interval, 7);
        let mut seen = Vec::new();
        for fps in [20_u64, 30, 60] {
            let mut slots = BTreeSet::new();
            let end = (u64::from(interval) * 5).min(120_000);
            let mut step = 0;
            while step * 1000 / fps < end {
                if let Some(b) = active_burst(config, step * 1000 / fps).unwrap() {
                    slots.insert((b.index, b.start_ms, b.end_ms));
                }
                step += 1;
            }
            seen.push(slots);
        }
        assert_eq!(seen[0], seen[1]);
        assert_eq!(seen[1], seen[2]);
        // Bursts stay in their slot, so at most one is ever active and there is no queue.
        for k in 0..50 {
            let b = burst_for_slot(config, k).unwrap();
            assert!(b.start_ms >= k * u64::from(interval));
            assert!(b.end_ms <= (k + 1) * u64::from(interval));
            assert_eq!(b.end_ms - b.start_ms, u64::from(burst_len_ms(interval)));
        }
    }
}

#[test]
fn different_seeds_differ_and_same_seed_reproduces_cells() {
    let input = fixture(240, 68);
    let a = cfg(0.3, 3000, 1);
    let b = cfg(0.3, 3000, 2);
    let t = burst_for_slot(a, 4).unwrap().start_ms;
    let out1 = apply_glitch(&input, a, t, false, BIG).unwrap();
    let out2 = apply_glitch(&input, a, t, false, BIG).unwrap();
    assert_eq!(out1.content_hash(), out2.content_hash());
    assert_ne!(out1, input);
    let tb = burst_for_slot(b, 4).unwrap().start_ms;
    assert_ne!(
        apply_glitch(&input, b, tb, false, BIG)
            .unwrap()
            .content_hash(),
        out1.content_hash()
    );
}

#[test]
fn identity_cases_return_input_exactly() {
    let input = fixture(4, 4);
    let on = cfg(0.5, 100, 3);
    let t = burst_for_slot(on, 2).unwrap().start_ms;
    assert_ne!(apply_glitch(&input, on, t, false, BIG).unwrap(), input);
    let zero = cfg(0.0, 100, 3);
    let off = GlitchConfig::parse(false, 0.5, 100, 3).unwrap();
    for config in [zero, off] {
        assert!(config.is_identity());
        assert_eq!(config.resource_bytes(16), 0);
        assert_eq!(config.affected_cells(16), 0);
        assert_eq!(apply_glitch(&input, config, t, false, BIG).unwrap(), input);
    }
    // Reduced motion wins immediately mid-burst and the next frame restores nothing to restore.
    let mid = apply_glitch(&input, on, t, false, BIG).unwrap();
    assert_ne!(mid, input);
    assert_eq!(apply_glitch(&input, on, t, true, BIG).unwrap(), input);
    assert_ne!(apply_glitch(&input, on, t, false, BIG).unwrap(), input);
    // After the burst ends the output equals the immutable input.
    let end = burst_for_slot(on, 2).unwrap().end_ms;
    assert_eq!(apply_glitch(&input, on, end, false, BIG).unwrap(), input);
}

#[test]
fn bounds_no_oob_glyphs_and_colors_untouched() {
    for (c, r) in [(1, 1), (1, 9), (2, 2), (4, 4), (240, 68)] {
        let input = fixture(c, r);
        let config = cfg(1.0, 100, 11);
        let cells = input.grid().cell_count();
        assert!(config.affected_cells(cells) <= MAX_AFFECTED_CELLS);
        assert!(config.affected_cells(cells) >= 1);
        for slot in 0..600 {
            let t = burst_for_slot(config, slot).unwrap().start_ms;
            let out = apply_glitch(&input, config, t, false, BIG).unwrap();
            assert_eq!(out.grid(), input.grid());
            let changed = out
                .cells()
                .iter()
                .zip(input.cells())
                .filter(|(a, b)| a != b)
                .count();
            assert!(changed <= config.affected_cells(cells) as usize);
            for (i, (o, s)) in out.cells().iter().zip(input.cells()).enumerate() {
                if o.ch != s.ch && o.fg == s.fg && o.bg == s.bg {
                    assert!(GLITCH_GLYPHS.contains(o.ch));
                } else if o != s {
                    // Displacement copies a cell from the same row within the bound.
                    let row = i / c as usize * c as usize;
                    let row_cells = &input.cells()[row..row + c as usize];
                    let x = i - row;
                    // (A cell hit twice may also carry a substituted glyph on a copied cell.)
                    assert!(row_cells.iter().enumerate().any(|(sx, cell)| {
                        sx.abs_diff(x) <= MAX_DISPLACEMENT_CELLS as usize
                            && cell.fg == o.fg
                            && cell.bg == o.bg
                            && (cell.ch == o.ch || GLITCH_GLYPHS.contains(o.ch))
                    }));
                }
            }
        }
    }
}

#[test]
fn invalid_configs_are_rejected_before_allocation() {
    for (s, i) in [
        (f64::NAN, 3000),
        (f64::INFINITY, 3000),
        (-0.01, 3000),
        (1.01, 3000),
        (0.1, 99),
        (0.1, 60_001),
        (0.1, 0),
        (0.1, u32::MAX),
    ] {
        assert_eq!(
            GlitchConfig::parse(true, s, i, 1),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration))
        );
    }
    assert!(GlitchConfig::parse(true, 0.0, 100, 1).is_ok());
    assert!(GlitchConfig::parse(true, 1.0, 60_000, 1).is_ok());
}

#[test]
fn budget_is_enforced_for_non_identity_only() {
    let input = fixture(240, 68);
    let config = cfg(1.0, 100, 1);
    let need = config.resource_bytes(input.grid().cell_count());
    assert_eq!(need, 240 * 68 * 12);
    let tight = Budget::new(need - 1, u64::MAX, u64::MAX);
    assert_eq!(
        apply_glitch(&input, config, 0, false, tight),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    assert!(apply_glitch(&input, config, 0, false, Budget::new(need, 0, 0)).is_ok());
    let zero = cfg(0.0, 100, 1);
    assert!(apply_glitch(&input, zero, 0, false, Budget::new(0, 0, 0)).is_ok());
}

#[test]
fn presets_and_descriptor() {
    const {
        assert!(!GLITCH_DESCRIPTOR.is_graph_node);
        assert!(!GLITCH_DESCRIPTOR.allocates_history);
        assert!(!GLITCH_DESCRIPTOR.allocates_offscreen_target);
    }
    let off = GlitchConfig::from_preset("off", 5).unwrap();
    let safe = GlitchConfig::from_preset("safe-default", 5).unwrap();
    let rest = GlitchConfig::from_preset("restrained", 5).unwrap();
    let rm = GlitchConfig::from_preset("reduced-motion", 5).unwrap();
    assert!(off.is_identity() && safe.is_identity() && rm.is_identity());
    assert_eq!((safe.strength_milli(), safe.interval_ms()), (100, 3000));
    assert!(!rest.is_identity());
    assert_eq!((rest.strength_milli(), rest.interval_ms()), (50, 5000));
    assert!(GlitchConfig::from_preset("nope", 5).is_none());
    assert!(GLITCH_PRESETS.iter().all(|p| !p.tooltip.is_empty()));
}

#[test]
fn six_hundred_step_run_is_stable_for_golden_hash() {
    let input = fixture(240, 68);
    let config = cfg(0.1, 3000, 42);
    let mut acc = 0_u64;
    let mut active = 0;
    for step in 0..600_u64 {
        let out = apply_glitch(&input, config, step * 50, false, BIG).unwrap();
        active += usize::from(out != input);
        acc = acc.rotate_left(5) ^ out.content_hash();
    }
    let again = (0..600_u64).fold(0_u64, |acc, step| {
        acc.rotate_left(5)
            ^ apply_glitch(&input, config, step * 50, false, BIG)
                .unwrap()
                .content_hash()
    });
    assert_eq!(acc, again);
    assert!(active > 0 && active < 600);
}
