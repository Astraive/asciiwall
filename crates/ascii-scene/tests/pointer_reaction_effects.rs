//! FX-003 bounded pointer force, reveal, magnetic-text and parallax reactions.

use ascii_core::{Budget, BudgetKind, Error, GridSize, MonitorId};
use ascii_scene::{
    CharCell, CharFrame, MAX_CATCHUP_TICKS, NormalizedPoint, POINTER_REACTIONS_DESCRIPTOR,
    POINTER_REACTIONS_PRESETS, PointerFeed, PointerInput, PointerReactionConfig,
    PointerReactionMode, PointerReactionState, PointerReactions, PointerReactionsConfig,
    PointerReactionsParams, ReactionSample,
};

const BIG: Budget = Budget::new(u64::MAX, u64::MAX, u64::MAX);

/// Every cell is unique: fg encodes its own (x, y) so the gather source can be decoded.
fn fixture(columns: u32, rows: u32) -> CharFrame {
    let grid = GridSize::new(columns, rows);
    let mut cells = Vec::new();
    for y in 0..rows {
        for x in 0..columns {
            cells.push(CharCell {
                ch: 'A',
                fg: [u8::try_from(x).unwrap(), u8::try_from(y).unwrap(), 9, 255],
                bg: [1, 2, 3, 255],
            });
        }
    }
    CharFrame::try_new(grid, cells).unwrap()
}

fn config(mode: PointerReactionMode, max_offset: i64) -> PointerReactionsConfig {
    PointerReactionsConfig::parse(PointerReactionsParams {
        mode,
        max_offset_cells: max_offset,
        strength: 5.0,
        ..PointerReactionsParams::default()
    })
    .unwrap()
}

fn sample(x: u16, y: u16) -> ReactionSample {
    ReactionSample {
        position: Some(NormalizedPoint::new(x, y)),
        scope_allows: true,
        reset: false,
    }
}

fn track(ms: u64) -> (u16, u16) {
    (
        u16::try_from(10_000 + ms * 40 % 40_000).unwrap(),
        u16::try_from(20_000 + ms * 13 % 20_000).unwrap(),
    )
}

#[test]
fn thousand_hz_never_exceeds_simulation_rate_and_matches_coalesced_input() {
    for mode in [
        PointerReactionMode::Attract,
        PointerReactionMode::Repel,
        PointerReactionMode::Magnetic,
        PointerReactionMode::Parallax,
        PointerReactionMode::Reveal,
    ] {
        let cfg = config(mode, 6);
        let tick = cfg.tick_ms();
        let input = fixture(40, 20);
        let grid = input.grid();
        let mut fast = PointerReactionState::new(cfg);
        let mut coalesced = PointerReactionState::new(cfg);
        for ms in 0..=600_u64 {
            let (x, y) = track(ms);
            fast.update(ms, &sample(x, y), grid, BIG).unwrap();
            if ms % tick == 0 {
                coalesced.update(ms, &sample(x, y), grid, BIG).unwrap();
            }
        }
        assert!(fast.stats().physics_ticks <= 600 / tick + 1, "{mode:?}");
        assert_eq!(fast.stats().physics_ticks, coalesced.stats().physics_ticks);
        assert_eq!(
            fast.apply(&input, false, BIG).unwrap(),
            coalesced.apply(&input, false, BIG).unwrap(),
            "{mode:?}"
        );
    }
}

#[test]
fn stalls_drop_ticks_instead_of_replaying_them() {
    let cfg = config(PointerReactionMode::Attract, 4);
    let grid = GridSize::new(20, 10);
    let mut state = PointerReactionState::new(cfg);
    state.update(0, &sample(30_000, 30_000), grid, BIG).unwrap();
    let ran = state
        .update(60_000, &sample(30_000, 30_000), grid, BIG)
        .unwrap();
    assert_eq!(ran, MAX_CATCHUP_TICKS);
    assert!(state.stats().dropped_ticks > 1000);
}

#[test]
fn displacement_modes_stay_within_max_offset_and_only_copy_input_or_blank() {
    for mode in [
        PointerReactionMode::Attract,
        PointerReactionMode::Repel,
        PointerReactionMode::Magnetic,
        PointerReactionMode::Parallax,
    ] {
        for max in [1_i64, 2, 4, 32] {
            for (columns, rows) in [(4, 4), (1, 1), (40, 20), (240, 68)] {
                let cfg = config(mode, max);
                let input = fixture(columns, rows);
                let grid = input.grid();
                let mut state = PointerReactionState::new(cfg);
                for step in 0..120_u64 {
                    let (x, y) = if step % 40 == 0 {
                        (0, 0)
                    } else {
                        (u16::MAX, u16::MAX - u16::try_from(step).unwrap())
                    };
                    state.update(step * 16, &sample(x, y), grid, BIG).unwrap();
                    let out = state.apply(&input, false, BIG).unwrap();
                    assert_eq!(out.grid(), grid);
                    for (index, cell) in out.cells().iter().enumerate() {
                        if *cell == CharCell::BLANK {
                            continue;
                        }
                        let (x, y) = (
                            index as i64 % i64::from(columns),
                            index as i64 / i64::from(columns),
                        );
                        let (sx, sy) = (i64::from(cell.fg[0]), i64::from(cell.fg[1]));
                        assert!((sx - x).abs() <= max && (sy - y).abs() <= max, "{mode:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn attract_and_repel_move_content_in_opposite_directions() {
    let input = fixture(40, 20);
    let grid = input.grid();
    let shifted = |mode| {
        let mut state = PointerReactionState::new(config(mode, 4));
        for step in 0..60_u64 {
            state
                .update(step * 16, &sample(32_768, 32_768), grid, BIG)
                .unwrap();
        }
        let out = state.apply(&input, false, BIG).unwrap();
        // A cell left of the focus (x = 16, y = 10).
        i64::from(out.cells()[10 * 40 + 16].fg[0]) - 16
    };
    let attract = shifted(PointerReactionMode::Attract);
    let repel = shifted(PointerReactionMode::Repel);
    assert!(attract < 0 && repel > 0, "{attract} {repel}");
}

#[test]
fn coincident_pointer_and_cell_center_do_not_divide_by_zero() {
    // Focus exactly on the centre of cell (1, 1) of a 4x4 grid: 1.5/4 * 65536 = 24576.
    for mode in [
        PointerReactionMode::Attract,
        PointerReactionMode::Repel,
        PointerReactionMode::Magnetic,
    ] {
        let input = fixture(4, 4);
        let mut state = PointerReactionState::new(config(mode, 2));
        state
            .update(0, &sample(24_576, 24_576), input.grid(), BIG)
            .unwrap();
        let out = state.apply(&input, false, BIG).unwrap();
        assert_eq!(out.cells()[5], input.cells()[5]);
    }
}

#[test]
fn reveal_fades_and_restores_exact_underlying_cells() {
    let cfg = PointerReactionsConfig::parse(PointerReactionsParams {
        mode: PointerReactionMode::Reveal,
        radius_cells: 3.0,
        strength: 5.0,
        reveal_hold_ms: 100,
        reveal_fade_ms: 200,
        ..PointerReactionsParams::default()
    })
    .unwrap();
    let input = fixture(40, 20);
    let grid = input.grid();
    let mut state = PointerReactionState::new(cfg);
    let index = 10 * 40 + 8;
    state.update(0, &sample(13_500, 33_000), grid, BIG).unwrap();
    let lit = state.apply(&input, false, BIG).unwrap();
    assert_ne!(lit.cells()[index], input.cells()[index]);
    // Lifted cells only change their foreground; glyphs and backgrounds stay.
    assert_eq!(lit.cells()[index].ch, input.cells()[index].ch);
    assert_eq!(lit.cells()[index].bg, input.cells()[index].bg);
    assert_eq!(state.retained_bytes(), 2 * 800);
    // Teleport far away: the old brush decays and must restore the exact base cells.
    let far = ReactionSample {
        position: Some(NormalizedPoint::new(60_000, 60_000)),
        scope_allows: true,
        reset: true,
    };
    let mut restored_at = None;
    for step in 1..60_u64 {
        state.update(step * 16, &far, grid, BIG).unwrap();
        let out = state.apply(&input, false, BIG).unwrap();
        if restored_at.is_none() && out.cells()[index] == input.cells()[index] {
            restored_at = Some(step * 16);
        }
    }
    let restored_at = restored_at.expect("brush must fade out");
    assert!((100..=400).contains(&restored_at), "{restored_at}");
    let end = state.apply(&input, false, BIG).unwrap();
    assert_eq!(end.cells()[10 * 40 + 8], input.cells()[10 * 40 + 8]);
    // Cells under the new brush differ; everything else equals the input.
    let differing = end
        .cells()
        .iter()
        .zip(input.cells())
        .filter(|(a, b)| a != b)
        .count();
    assert!(differing > 0 && differing < 60, "{differing}");
}

#[test]
fn unavailable_feed_denied_scope_and_unknown_classification_pass_through() {
    let input = fixture(40, 20);
    let grid = input.grid();
    for mode in [
        PointerReactionMode::Attract,
        PointerReactionMode::Parallax,
        PointerReactionMode::Reveal,
    ] {
        let mut state = PointerReactionState::new(config(mode, 4));
        for step in 0..30_u64 {
            state
                .update(step * 16, &sample(1_000, 1_000), grid, BIG)
                .unwrap();
        }
        assert_ne!(state.apply(&input, false, BIG).unwrap(), input, "{mode:?}");
        let unknown = ReactionSample {
            scope_allows: false,
            ..sample(1_000, 1_000)
        };
        state.update(480, &unknown, grid, BIG).unwrap();
        assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
        assert_eq!(state.retained_bytes(), 0);
        state.update(32, &sample(1_000, 1_000), grid, BIG).unwrap();
        let none = ReactionSample {
            position: None,
            scope_allows: true,
            reset: false,
        };
        state.update(512, &none, grid, BIG).unwrap();
        assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
        assert!(state.stats().resets >= 2);
    }
}

#[test]
fn samples_derive_from_int001_steps_and_teleports_never_interpolate() {
    let id = MonitorId::new([1; 16]).unwrap();
    let other = MonitorId::new([2; 16]).unwrap();
    let mut reactions = PointerReactions::new(PointerReactionConfig::standard());
    let mut step = |at_ms: u64, output: MonitorId, x: u16| {
        reactions.step(
            16,
            &PointerInput {
                at_ms,
                feed: PointerFeed::Global,
                output: Some(output),
                position: Some(NormalizedPoint::new(x, 30_000)),
                buttons: &[],
            },
        )
    };
    let first = step(0, id, 4_000);
    assert!(ReactionSample::from_step(&first, true).position.is_some());
    assert!(ReactionSample::from_step(&first, false).position.is_some());
    let moved = step(16, other, 60_000);
    let derived = ReactionSample::from_step(&moved, true);
    assert!(derived.reset);

    let input = fixture(40, 20);
    let grid = input.grid();
    let mut state = PointerReactionState::new(config(PointerReactionMode::Attract, 4));
    state
        .update(0, &ReactionSample::from_step(&first, true), grid, BIG)
        .unwrap();
    // A reset snaps the focus, so the very next apply has no trail toward the old point.
    state.update(16, &derived, grid, BIG).unwrap();
    let mut snapped = PointerReactionState::new(config(PointerReactionMode::Attract, 4));
    snapped.update(16, &derived, grid, BIG).unwrap();
    let left = state.apply(&input, false, BIG).unwrap();
    assert_ne!(left, input);
    assert_eq!(
        left.cells()[10 * 40 + 36],
        snapped.apply(&input, false, BIG).unwrap().cells()[10 * 40 + 36]
    );
}

#[test]
fn disabled_and_zero_strength_are_identity_without_resources() {
    let input = fixture(240, 68);
    let grid = input.grid();
    let zero = |mode| {
        PointerReactionsConfig::parse(PointerReactionsParams {
            mode,
            strength: 0.0,
            ..PointerReactionsParams::default()
        })
        .unwrap()
    };
    let configs = [
        PointerReactionsConfig::from_preset("off").unwrap(),
        zero(PointerReactionMode::Attract),
        zero(PointerReactionMode::Reveal),
        config(PointerReactionMode::Parallax, 0),
        config(PointerReactionMode::Attract, 0),
    ];
    for cfg in configs {
        assert!(cfg.is_identity());
        assert_eq!(cfg.resource_bytes(grid.cell_count()), 0);
        let mut state = PointerReactionState::new(cfg);
        state
            .update(0, &sample(1, 1), grid, Budget::new(0, 0, 0))
            .unwrap();
        assert_eq!(state.stats().physics_ticks, 0);
        assert_eq!(state.retained_bytes(), 0);
        assert_eq!(
            state.apply(&input, false, Budget::new(0, 0, 0)).unwrap(),
            input
        );
    }
    let descriptor = std::hint::black_box(POINTER_REACTIONS_DESCRIPTOR);
    assert!(!descriptor.allocates_history && !descriptor.allocates_offscreen_target);
    assert!(!descriptor.is_graph_node);
}

#[test]
fn budget_is_enforced_before_allocation_at_maximum_configuration() {
    let input = fixture(240, 68);
    let grid = input.grid();
    let reveal = config(PointerReactionMode::Reveal, 32);
    let cells = grid.cell_count();
    assert_eq!(reveal.resource_bytes(cells), cells * 14);
    assert_eq!(
        config(PointerReactionMode::Attract, 32).resource_bytes(cells),
        cells * 12
    );
    let tight = Budget::new(cells * 14 - 1, u64::MAX, u64::MAX);
    let mut state = PointerReactionState::new(reveal);
    assert_eq!(
        state.update(0, &sample(5, 5), grid, tight),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    assert_eq!(state.retained_bytes(), 0);
    assert!(state.apply(&input, false, tight).is_ok()); // inactive state is a pass-through
    let mut ok = PointerReactionState::new(reveal);
    ok.update(
        0,
        &sample(5, 5),
        grid,
        Budget::new(cells * 14, u64::MAX, u64::MAX),
    )
    .unwrap();
    assert!(ok.retained_bytes() <= cells * 2);
}

#[test]
fn reduced_motion_disables_displacement_but_keeps_gentle_reveal() {
    let input = fixture(40, 20);
    let grid = input.grid();
    for mode in [
        PointerReactionMode::Attract,
        PointerReactionMode::Repel,
        PointerReactionMode::Magnetic,
        PointerReactionMode::Parallax,
    ] {
        let mut state = PointerReactionState::new(config(mode, 32));
        state.update(0, &sample(1000, 1000), grid, BIG).unwrap();
        assert_eq!(state.apply(&input, true, BIG).unwrap(), input);
        assert_ne!(state.apply(&input, false, BIG).unwrap(), input);
    }
    let mut state = PointerReactionState::new(config(PointerReactionMode::Reveal, 0));
    state.update(0, &sample(30_000, 30_000), grid, BIG).unwrap();
    assert_ne!(state.apply(&input, true, BIG).unwrap(), input);
}

#[test]
fn invalid_parameters_are_rejected_before_any_state_exists() {
    let base = PointerReactionsParams::default();
    let bad = [
        PointerReactionsParams {
            radius_cells: f64::NAN,
            ..base
        },
        PointerReactionsParams {
            radius_cells: f64::INFINITY,
            ..base
        },
        PointerReactionsParams {
            radius_cells: 0.49,
            ..base
        },
        PointerReactionsParams {
            radius_cells: 100.5,
            ..base
        },
        PointerReactionsParams {
            strength: -0.1,
            ..base
        },
        PointerReactionsParams {
            strength: 5.01,
            ..base
        },
        PointerReactionsParams {
            strength: f64::NAN,
            ..base
        },
        PointerReactionsParams {
            smoothing_ms: 1001,
            ..base
        },
        PointerReactionsParams {
            max_offset_cells: 33,
            ..base
        },
        PointerReactionsParams {
            max_offset_cells: -1,
            ..base
        },
        PointerReactionsParams { sim_hz: 0, ..base },
        PointerReactionsParams {
            sim_hz: 121,
            ..base
        },
        PointerReactionsParams {
            spring_stiffness: 0.0,
            ..base
        },
        PointerReactionsParams {
            spring_friction: f64::NEG_INFINITY,
            ..base
        },
        PointerReactionsParams {
            reveal_hold_ms: 5001,
            ..base
        },
        PointerReactionsParams {
            reveal_fade_ms: 0,
            ..base
        },
    ];
    for params in bad {
        assert!(PointerReactionsConfig::parse(params).is_err(), "{params:?}");
    }
    for (radius, strength, smoothing, offset) in [(0.5, 0.0, 0, 0), (100.0, 5.0, 1000, 32)] {
        assert!(
            PointerReactionsConfig::parse(PointerReactionsParams {
                radius_cells: radius,
                strength,
                smoothing_ms: smoothing,
                max_offset_cells: offset,
                ..base
            })
            .is_ok()
        );
    }
    assert!(PointerReactionsConfig::from_preset("missing").is_none());
}

#[test]
fn presets_are_safe_and_expose_tooltips() {
    assert_eq!(POINTER_REACTIONS_PRESETS[0].id, "off");
    for preset in POINTER_REACTIONS_PRESETS {
        assert!(!preset.tooltip.is_empty());
        assert!(PointerReactionsConfig::from_preset(preset.id).is_some());
    }
    let gentle = PointerReactionsConfig::from_preset("gentle-attract").unwrap();
    assert_eq!(gentle.mode(), PointerReactionMode::Attract);
    let parallax = PointerReactionsConfig::from_preset("parallax").unwrap();
    assert_eq!(parallax.max_offset(), 2);
    assert_eq!(PointerReactionMode::Magnetic.id(), "magnetic");
    for mode in POINTER_REACTIONS_DESCRIPTOR.registry_modes {
        assert_ne!(mode, "magnetic");
    }
}

#[test]
fn grid_change_releases_state_and_never_reads_stale_references() {
    let small = fixture(8, 8);
    let large = fixture(40, 20);
    let mut state = PointerReactionState::new(config(PointerReactionMode::Reveal, 4));
    state
        .update(0, &sample(30_000, 30_000), large.grid(), BIG)
        .unwrap();
    assert!(state.retained_bytes() > 0);
    // Applying to a differently sized frame is a pass-through, not an out-of-bounds read.
    assert_eq!(state.apply(&small, false, BIG).unwrap(), small);
    state
        .update(16, &sample(30_000, 30_000), small.grid(), BIG)
        .unwrap();
    assert_eq!(state.retained_bytes(), 2 * 64);
    assert_eq!(state.apply(&large, false, BIG).unwrap(), large);
}

#[test]
fn six_hundred_step_runs_are_reproducible() {
    let run = |mode, columns, rows| {
        let input = fixture(columns, rows);
        let mut state = PointerReactionState::new(config(mode, 4));
        let mut hash = 0_u64;
        for step in 0..600_u64 {
            let (x, y) = track(step * 16);
            state
                .update(step * 16, &sample(x, y), input.grid(), BIG)
                .unwrap();
            hash = hash.rotate_left(5) ^ state.apply(&input, false, BIG).unwrap().content_hash();
        }
        hash
    };
    for mode in [
        PointerReactionMode::Attract,
        PointerReactionMode::Magnetic,
        PointerReactionMode::Parallax,
        PointerReactionMode::Reveal,
    ] {
        for (c, r) in [(4, 4), (240, 68)] {
            assert_eq!(run(mode, c, r), run(mode, c, r));
        }
    }
}
