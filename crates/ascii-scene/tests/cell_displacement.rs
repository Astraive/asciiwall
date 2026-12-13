use ascii_core::{Budget, BudgetKind, Error, GridSize, MalformedReason};
use ascii_scene::{
    CELL_DISPLACEMENT_DESCRIPTOR, CELL_DISPLACEMENT_PRESETS, CellDisplacementConfig, CharCell,
    CharFrame, apply_cell_displacement, displacement_at,
};

const BIG: Budget = Budget::new(u64::MAX, u64::MAX, u64::MAX);

fn fixture(columns: u32, rows: u32) -> CharFrame {
    let grid = GridSize::new(columns, rows);
    let cells = (0..grid.cell_count())
        .map(|index| {
            let i = u8::try_from(index % 251).unwrap();
            if index % 5 == 0 {
                CharCell::BLANK
            } else {
                CharCell {
                    ch: char::from(b'A' + u8::try_from(index % 26).unwrap()),
                    fg: [i, 255 - i, 40, 255],
                    bg: [1, 2, 3, 255],
                }
            }
        })
        .collect();
    CharFrame::try_new(grid, cells).unwrap()
}

fn cfg(max: i64, seed: u32) -> CellDisplacementConfig {
    CellDisplacementConfig::parse(max, seed).unwrap()
}

#[test]
fn offset_zero_is_identity_with_no_resources() {
    for (c, r) in [(4, 4), (240, 68), (1, 1), (1, 9)] {
        let input = fixture(c, r);
        let config = cfg(0, 7);
        assert!(config.is_identity());
        assert_eq!(config.resource_bytes(input.grid().cell_count()), 0);
        for t in [0, 1234, 600_000] {
            assert_eq!(
                apply_cell_displacement(&input, config, t, false, Budget::new(0, 0, 0)).unwrap(),
                input
            );
        }
    }
    let descriptor = std::hint::black_box(CELL_DISPLACEMENT_DESCRIPTOR);
    assert!(!descriptor.allocates_history);
    assert!(!descriptor.allocates_offscreen_target);
    assert_eq!(CELL_DISPLACEMENT_DESCRIPTOR.max_offset_default, 0);
}

#[test]
fn field_never_exceeds_max_offset_and_output_only_holds_input_or_blank() {
    for max in [1, 2, 7, 32] {
        for (c, r) in [(4, 4), (3, 17), (240, 68)] {
            let input = fixture(c, r);
            let config = cfg(max, 99);
            for step in 0..600_u64 {
                let t = step * 16;
                let out = apply_cell_displacement(&input, config, t, false, BIG).unwrap();
                assert_eq!(out.grid(), input.grid());
                for y in 0..r {
                    for x in 0..c {
                        let (dx, dy) = displacement_at(config, x, y, t);
                        assert!(dx.abs() <= max && dy.abs() <= max);
                        let (sx, sy) = (i64::from(x) + dx, i64::from(y) + dy);
                        let expected =
                            if (0..i64::from(c)).contains(&sx) && (0..i64::from(r)).contains(&sy) {
                                input.cells()[usize::try_from(sy * i64::from(c) + sx).unwrap()]
                            } else {
                                CharCell::BLANK
                            };
                        assert_eq!(out.cells()[(y * c + x) as usize], expected);
                    }
                }
            }
            if c == 240 {
                break;
            }
        }
    }
}

#[test]
fn small_grid_edges_fill_blank_and_reproduce() {
    let input = fixture(4, 4);
    let config = cfg(32, 3);
    let first = apply_cell_displacement(&input, config, 5000, false, BIG).unwrap();
    let again = apply_cell_displacement(&input, config, 5000, false, BIG).unwrap();
    assert_eq!(first.content_hash(), again.content_hash());
    // Offsets far larger than a 4x4 grid still never leave it.
    assert!(
        first
            .cells()
            .iter()
            .all(|cell| { *cell == CharCell::BLANK || input.cells().contains(cell) })
    );
    let one = fixture(1, 1);
    let out = apply_cell_displacement(&one, config, 0, false, BIG).unwrap();
    assert!(out.cells()[0] == CharCell::BLANK || out.cells()[0] == one.cells()[0]);
}

#[test]
fn deterministic_over_600_steps_and_input_untouched() {
    let input = fixture(240, 68);
    let snapshot = input.clone();
    let config = CellDisplacementConfig::from_preset("gentle").unwrap();
    let run = || {
        (0..600_u64)
            .map(|step| {
                apply_cell_displacement(&input, config, step * 16, false, BIG)
                    .unwrap()
                    .content_hash()
            })
            .collect::<Vec<_>>()
    };
    let first = run();
    assert_eq!(first, run());
    assert_eq!(input, snapshot);
    assert!(
        first.windows(2).any(|pair| pair[0] != pair[1]),
        "field moves with time"
    );
}

#[test]
fn seed_changes_field_only() {
    let input = fixture(32, 16);
    let a = apply_cell_displacement(&input, cfg(4, 1), 800, false, BIG).unwrap();
    let b = apply_cell_displacement(&input, cfg(4, 2), 800, false, BIG).unwrap();
    assert_ne!(a.content_hash(), b.content_hash());
}

#[test]
fn reduced_motion_is_identity_and_resumes() {
    let input = fixture(16, 8);
    let config = cfg(3, 5);
    let moving = apply_cell_displacement(&input, config, 900, false, BIG).unwrap();
    assert_ne!(moving, input);
    assert_eq!(
        apply_cell_displacement(&input, config, 900, true, BIG).unwrap(),
        input
    );
    assert_eq!(
        apply_cell_displacement(&input, config, 900, false, BIG).unwrap(),
        moving
    );
}

#[test]
fn invalid_configs_rejected_before_allocation() {
    for bad in [-1_i64, 33, 256, 1 << 40, i64::MIN, i64::MAX] {
        assert_eq!(
            CellDisplacementConfig::parse(bad, 0),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration))
        );
    }
    assert!(CellDisplacementConfig::from_preset("nope").is_none());
    assert!(CellDisplacementConfig::parse(0, 0).is_ok());
    assert!(CellDisplacementConfig::parse(32, u32::MAX).is_ok());
}

#[test]
fn budget_is_enforced_before_output_allocation() {
    let input = fixture(240, 68);
    let config = cfg(32, 0);
    let needed = config.resource_bytes(input.grid().cell_count());
    assert_eq!(needed, 240 * 68 * 12);
    assert_eq!(
        apply_cell_displacement(
            &input,
            config,
            0,
            false,
            Budget::new(needed - 1, u64::MAX, u64::MAX)
        ),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    assert!(
        apply_cell_displacement(
            &input,
            config,
            0,
            false,
            Budget::new(needed, u64::MAX, u64::MAX)
        )
        .is_ok()
    );
}

#[test]
fn presets_match_descriptors() {
    assert_eq!(CELL_DISPLACEMENT_PRESETS[0].id, "identity");
    assert!(
        CellDisplacementConfig::from_preset("identity")
            .unwrap()
            .is_identity()
    );
    assert_eq!(
        CellDisplacementConfig::from_preset("gentle")
            .unwrap()
            .max_offset(),
        1
    );
    for preset in CELL_DISPLACEMENT_PRESETS {
        assert!(!preset.tooltip.is_empty());
    }
}
