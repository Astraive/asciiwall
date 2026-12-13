use std::time::Instant;

use ascii_core::{Budget, BudgetKind, Error, GridSize, MalformedReason};
use ascii_scene::{
    CharCell, CharFrame, LifecycleKind, WINDOW_REACTIONS_DESCRIPTOR, WINDOW_REACTIONS_FORCE_CLAMP,
    WINDOW_REACTIONS_MAX_BYTES_PER_CELL, WINDOW_REACTIONS_MAX_EVENTS_PER_STEP,
    WINDOW_REACTIONS_MAX_RIPPLES, WINDOW_REACTIONS_MAX_WINDOWS, WINDOW_REACTIONS_PRESETS,
    WindowFeed, WindowLifecycleEvent, WindowMode, WindowObstacle, WindowReactions,
    WindowReactionsConfig, WindowRect, WindowStepInput,
};

const BIG: Budget = Budget::new(u64::MAX, u64::MAX, u64::MAX);

const PINNED_HASHES: [(&str, u64); 14] = [
    ("none 4x4", 0xa801f54b338cc55d),
    ("gentle-avoid 4x4", 0x07a85572a9076161),
    ("max-avoid 4x4", 0xb441632dce355b2e),
    ("max-wake 4x4", 0x33aaeeb7138153c7),
    ("max-glow 4x4", 0x13b17aab9d8bdb81),
    ("min-avoid 4x4", 0xa801f54b338cc55d),
    ("all 4x4", 0xb36e6e9bf7ee4e3e),
    ("none 240x68", 0x6532d10378508e3d),
    ("gentle-avoid 240x68", 0x060c9014d5449e84),
    ("max-avoid 240x68", 0xf75f67d13b27a292),
    ("max-wake 240x68", 0x8bfc52e79f4a1603),
    ("max-glow 240x68", 0x2826a35dc09e739b),
    ("min-avoid 240x68", 0x6532d10378508e3d),
    ("all 240x68", 0xef348f94b6f5206d),
];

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

fn cfg(mode: &str, margin: i64, strength: f64, decay: i64) -> WindowReactionsConfig {
    WindowReactionsConfig::parse(mode, margin, strength, decay).unwrap()
}

fn rect(x: i32, y: i32, width: u32, height: u32) -> WindowRect {
    WindowRect {
        x,
        y,
        width,
        height,
    }
}

fn win(token: u64, generation: u32, r: WindowRect) -> WindowObstacle {
    WindowObstacle {
        token,
        generation,
        rect: r,
        weight_q8: 255,
    }
}

fn available<'a>(windows: &'a [WindowObstacle]) -> WindowStepInput<'a> {
    WindowStepInput {
        feed: WindowFeed::Available,
        windows,
        events: &[],
        focused: None,
        workspace_changed: false,
    }
}

fn with_feed(feed: WindowFeed) -> WindowStepInput<'static> {
    WindowStepInput {
        feed,
        windows: &[],
        events: &[],
        focused: None,
        workspace_changed: false,
    }
}

#[test]
fn parameters_are_validated_before_allocation() {
    let bad = Error::Malformed(MalformedReason::InvalidConfiguration);
    for (mode, margin, strength, decay) in [
        ("bogus", 2, 0.5, 250),
        ("avoid", -1, 0.5, 250),
        ("avoid", 33, 0.5, 250),
        ("avoid", 2, -0.1, 250),
        ("avoid", 2, 5.01, 250),
        ("avoid", 2, f64::NAN, 250),
        ("avoid", 2, f64::INFINITY, 250),
        ("avoid", 2, 0.5, -1),
        ("avoid", 2, 0.5, 3001),
    ] {
        assert_eq!(
            WindowReactionsConfig::parse(mode, margin, strength, decay),
            Err(bad),
            "{mode} {margin} {strength} {decay}"
        );
    }
    for (mode, margin, strength, decay) in [
        ("none", 0, 0.0, 0),
        ("wake", 32, 5.0, 3000),
        ("edge-glow", 2, 0.5, 250),
    ] {
        assert!(WindowReactionsConfig::parse(mode, margin, strength, decay).is_ok());
    }
    // An over-budget config is refused before any state exists.
    let wake = cfg("wake", 2, 0.5, 250);
    assert_eq!(
        WindowReactions::new(wake, GridSize::new(240, 68), Budget::new(10, 10, 10)).unwrap_err(),
        Error::BudgetExceeded(BudgetKind::FrameBytes)
    );
}

#[test]
fn presets_match_the_contract() {
    let off = WindowReactionsConfig::from_preset("off").unwrap();
    assert!(off.is_identity());
    assert_eq!(off.mode(), WindowMode::None);
    let avoid = WindowReactionsConfig::from_preset("gentle-avoid").unwrap();
    assert_eq!(
        (
            avoid.mode(),
            avoid.margin_cells(),
            avoid.strength_milli(),
            avoid.decay_ms()
        ),
        (WindowMode::Avoid, 2, 500, 250)
    );
    let glow = WindowReactionsConfig::from_preset("subtle-edge-glow").unwrap();
    assert_eq!(glow.mode(), WindowMode::EdgeGlow);
    assert!(WindowReactionsConfig::from_preset("nope").is_none());
    assert_eq!(WINDOW_REACTIONS_PRESETS.len(), 3);
    let descriptor = std::hint::black_box(WINDOW_REACTIONS_DESCRIPTOR);
    assert_eq!(descriptor.default_mode, "none");
    assert!(descriptor.settings_keys.is_empty());
    assert!(!descriptor.allocates_history && !descriptor.allocates_offscreen_target);
    assert!(!descriptor.is_graph_node);
}

#[test]
fn disabled_and_zero_strength_are_identity_with_no_resources() {
    for config in [
        cfg("none", 2, 0.5, 250),
        cfg("avoid", 2, 0.0, 250),
        cfg("wake", 32, 0.0, 3000),
        cfg("edge-glow", 2, 0.0, 250),
    ] {
        assert!(config.is_identity());
        assert_eq!(config.resource_bytes(16_320), 0);
        for (c, r) in [(4, 4), (240, 68)] {
            let input = fixture(c, r);
            let mut state =
                WindowReactions::new(config, input.grid(), Budget::new(0, 0, 0)).unwrap();
            assert_eq!(state.retained_bytes(), 0);
            let windows = [win(1, 1, rect(0, 0, 3, 3))];
            for _ in 0..30 {
                state.step(16, &available(&windows));
                assert_eq!(
                    state.apply(&input, false, Budget::new(0, 0, 0)).unwrap(),
                    input
                );
            }
            assert_eq!(state.tracked_windows(), 0);
        }
    }
}

#[test]
fn avoid_pushes_glyphs_away_within_margin_and_is_bounded() {
    let input = fixture(40, 20);
    let mut state = WindowReactions::new(cfg("avoid", 3, 5.0, 250), input.grid(), BIG).unwrap();
    let windows = [win(1, 1, rect(15, 5, 10, 8))];
    state.step(16, &available(&windows));
    let out = state.apply(&input, false, BIG).unwrap();
    assert_eq!(out.grid(), input.grid());
    let mut changed = 0;
    for y in 0..20_u32 {
        for x in 0..40_u32 {
            let index = (y * 40 + x) as usize;
            let dist_x = (15_i64 - i64::from(x)).max(i64::from(x) - 24).max(0);
            let dist_y = (5_i64 - i64::from(y)).max(i64::from(y) - 12).max(0);
            let far = dist_x.max(dist_y) > 3 + 3;
            if far {
                assert_eq!(out.cells()[index], input.cells()[index], "({x},{y})");
            }
            if out.cells()[index] != input.cells()[index] {
                changed += 1;
            }
            // Every output cell is some input cell: nothing is invented or out of bounds.
            assert!(input.cells().contains(&out.cells()[index]));
        }
    }
    assert!(changed > 0);
    // Strength 0.5 is gentler than strength 5.
    let mut gentle = WindowReactions::new(cfg("avoid", 3, 0.5, 250), input.grid(), BIG).unwrap();
    gentle.step(16, &available(&windows));
    assert!(gentle.apply(&input, false, BIG).unwrap() != out);
}

#[test]
fn reduced_motion_disables_displacement_but_not_state() {
    let input = fixture(30, 12);
    let mut state = WindowReactions::new(cfg("avoid", 4, 5.0, 250), input.grid(), BIG).unwrap();
    state.step(16, &available(&[win(1, 1, rect(10, 3, 8, 5))]));
    assert_eq!(state.apply(&input, true, BIG).unwrap(), input);
    assert_ne!(state.apply(&input, false, BIG).unwrap(), input);
    assert_eq!(state.config().strength_milli(), 5000);
}

#[test]
fn overlapping_negative_origin_and_cross_output_rects_stay_bounded() {
    let input = fixture(40, 20);
    let mut state = WindowReactions::new(cfg("avoid", 32, 5.0, 250), input.grid(), BIG).unwrap();
    let mut windows = Vec::new();
    for i in 0..10_i32 {
        windows.push(win(
            u64::try_from(i).unwrap(),
            1,
            rect(-5 + i, -3 + i, 12, 9),
        ));
    }
    windows.push(win(
        100,
        1,
        rect(-1_000_000, -1_000_000, 1_048_000, 1_000_100),
    ));
    windows.push(win(101, 1, rect(35, 15, 500_000, 500_000)));
    state.step(16, &available(&windows));
    let out = state.apply(&input, false, BIG).unwrap();
    assert_eq!(out.cells().len(), input.cells().len());
    for cell in out.cells() {
        assert!(input.cells().contains(cell));
    }
    // The force clamp bounds the displacement of any cell.
    let clamp = i64::from(WINDOW_REACTIONS_FORCE_CLAMP);
    for y in 0..20_i64 {
        for x in 0..40_i64 {
            let cell = out.cells()[usize::try_from(y * 40 + x).unwrap()];
            let found = (-clamp..=clamp).any(|dy| {
                (-clamp..=clamp).any(|dx| {
                    let sx = (x - dx).clamp(0, 39);
                    let sy = (y - dy).clamp(0, 19);
                    input.cells()[usize::try_from(sy * 40 + sx).unwrap()] == cell
                })
            });
            assert!(found);
        }
    }
}

#[test]
fn storm_of_1000_events_stays_bounded_and_ends_at_latest_shape() {
    let input = fixture(240, 68);
    let mut state = WindowReactions::new(cfg("wake", 8, 5.0, 250), input.grid(), BIG).unwrap();
    let retained = state.retained_bytes();
    assert_eq!(retained, 240 * 68 * 3);
    state.step(16, &available(&[win(7, 1, rect(10, 10, 40, 20))]));
    let started = Instant::now();
    let mut last = rect(10, 10, 40, 20);
    for i in 0..1000_i32 {
        last = rect(
            10 + (i % 97),
            10 + (i % 31),
            40 + (i % 13) as u32,
            20 + (i % 7) as u32,
        );
        let windows = [win(7, 1, last)];
        state.step(1, &available(&windows));
        assert_eq!(state.tracked_windows(), 1);
        assert_eq!(state.retained_bytes(), retained);
    }
    let elapsed = started.elapsed();
    assert!(elapsed.as_secs() < 30, "storm took {elapsed:?}");
    assert!(state.stats().wake_injections <= 1000);
    // Ends at the latest shape: a fresh state fed only the final rect and then the same decay
    // yields the same avoidance (membership holds only the latest rectangle).
    let mut avoid = WindowReactions::new(cfg("avoid", 8, 5.0, 250), input.grid(), BIG).unwrap();
    avoid.step(16, &available(&[win(7, 1, rect(10, 10, 40, 20))]));
    for i in 0..1000_i32 {
        let r = rect(
            10 + (i % 97),
            10 + (i % 31),
            40 + (i % 13) as u32,
            20 + (i % 7) as u32,
        );
        avoid.step(1, &available(&[win(7, 1, r)]));
    }
    let mut fresh = WindowReactions::new(cfg("avoid", 8, 5.0, 250), input.grid(), BIG).unwrap();
    fresh.step(16, &available(&[win(7, 1, last)]));
    assert_eq!(
        avoid.apply(&input, false, BIG).unwrap().content_hash(),
        fresh.apply(&input, false, BIG).unwrap().content_hash()
    );
    // The wake field decays to nothing within the decay interval.
    for _ in 0..20 {
        state.step(16, &available(&[win(7, 1, last)]));
    }
    assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
    // Excess windows are dropped, not queued.
    let many: Vec<_> = (0..200_u64).map(|t| win(t, 1, rect(0, 0, 2, 2))).collect();
    state.step(16, &available(&many));
    assert_eq!(state.tracked_windows(), WINDOW_REACTIONS_MAX_WINDOWS);
    assert_eq!(
        state.stats().windows_dropped,
        200 - WINDOW_REACTIONS_MAX_WINDOWS as u64
    );
}

#[test]
fn wake_leaves_flow_behind_and_decays() {
    let input = fixture(60, 20);
    let mut state = WindowReactions::new(cfg("wake", 3, 5.0, 250), input.grid(), BIG).unwrap();
    state.step(16, &available(&[win(1, 1, rect(5, 5, 10, 8))]));
    assert_eq!(
        state.apply(&input, false, BIG).unwrap(),
        input,
        "no first-sight wake"
    );
    state.step(16, &available(&[win(1, 1, rect(25, 5, 10, 8))]));
    let moved = state.apply(&input, false, BIG).unwrap();
    assert_ne!(moved, input);
    for _ in 0..40 {
        state.step(16, &available(&[win(1, 1, rect(25, 5, 10, 8))]));
    }
    assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
}

#[test]
fn destroyed_reused_and_workspace_changed_windows_never_transfer() {
    let input = fixture(40, 20);
    let config = cfg("avoid", 4, 5.0, 250);
    let mut state = WindowReactions::new(config, input.grid(), BIG).unwrap();
    state.step(16, &available(&[win(9, 1, rect(10, 5, 10, 8))]));
    assert_ne!(state.apply(&input, false, BIG).unwrap(), input);
    // Destruction: the next membership no longer contains it.
    state.step(16, &available(&[]));
    assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
    // Reused handle: same token, new generation, different place: no inherited wake or rect.
    let mut wake = WindowReactions::new(cfg("wake", 4, 5.0, 250), input.grid(), BIG).unwrap();
    wake.step(16, &available(&[win(9, 1, rect(10, 5, 10, 8))]));
    wake.step(16, &available(&[win(9, 2, rect(25, 5, 10, 8))]));
    assert_eq!(
        wake.apply(&input, false, BIG).unwrap(),
        input,
        "reuse made no fake move"
    );
    assert_eq!(wake.stats().wake_injections, 0);
    // Workspace change: rebuild without a move burst.
    wake.step(16, &available(&[win(9, 2, rect(25, 5, 10, 8))]));
    let moved = [win(9, 2, rect(5, 5, 10, 8))];
    let rebuild = WindowStepInput {
        workspace_changed: true,
        ..available(&moved)
    };
    wake.step(16, &rebuild);
    assert_eq!(wake.apply(&input, false, BIG).unwrap(), input);
    assert_eq!(wake.stats().wake_injections, 0);
    assert_eq!(wake.stats().rebuilds, 2);
}

#[test]
fn feed_revocation_decays_within_interval_and_lock_clears_immediately() {
    let input = fixture(40, 20);
    let mut state = WindowReactions::new(cfg("avoid", 4, 5.0, 250), input.grid(), BIG).unwrap();
    state.step(16, &available(&[win(1, 1, rect(10, 5, 10, 8))]));
    let full = state.apply(&input, false, BIG).unwrap();
    state.step(100, &with_feed(WindowFeed::Unavailable));
    let partial = state.apply(&input, false, BIG).unwrap();
    assert!(state.influence_q16() > 0 && state.influence_q16() < 65_536);
    assert_ne!(partial, input);
    assert_ne!(partial, full);
    state.step(150, &with_feed(WindowFeed::Unavailable));
    assert_eq!(state.influence_q16(), 0);
    assert_eq!(state.tracked_windows(), 0);
    assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
    // Resumption rebuilds without inheriting anything.
    state.step(16, &available(&[win(1, 1, rect(10, 5, 10, 8))]));
    assert_eq!(state.apply(&input, false, BIG).unwrap(), full);
    // Lock clears at once, even mid-influence.
    state.step(16, &with_feed(WindowFeed::Locked));
    assert_eq!(state.influence_q16(), 0);
    assert_eq!(state.tracked_windows(), 0);
    assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
    // Zero decay clears at the first unavailable step.
    let mut instant = WindowReactions::new(cfg("avoid", 4, 5.0, 0), input.grid(), BIG).unwrap();
    instant.step(16, &available(&[win(1, 1, rect(10, 5, 10, 8))]));
    instant.step(1, &with_feed(WindowFeed::Unavailable));
    assert_eq!(instant.apply(&input, false, BIG).unwrap(), input);
}

#[test]
fn edge_glow_only_lifts_nearby_glyph_colors() {
    let input = fixture(40, 20);
    let mut state = WindowReactions::new(cfg("edge-glow", 3, 5.0, 250), input.grid(), BIG).unwrap();
    state.step(16, &available(&[win(1, 1, rect(15, 5, 10, 8))]));
    let out = state.apply(&input, false, BIG).unwrap();
    let mut lifted = 0;
    for (a, b) in input.cells().iter().zip(out.cells()) {
        assert_eq!(a.ch, b.ch);
        assert_eq!(a.bg, b.bg);
        assert_eq!(a.fg[3], b.fg[3]);
        for c in 0..3 {
            assert!(b.fg[c] >= a.fg[c]);
        }
        if a != b {
            lifted += 1;
        }
    }
    assert!(lifted > 0);
    // Reduced motion keeps the static glow (no displacement layer involved).
    assert_eq!(state.apply(&input, true, BIG).unwrap(), out);
}

#[test]
fn lifecycle_ripple_fires_only_on_qualified_events_and_is_bounded() {
    let input = fixture(60, 30);
    let off = cfg("none", 2, 5.0, 400);
    let mut disabled = WindowReactions::new(off, input.grid(), BIG).unwrap();
    let event = WindowLifecycleEvent {
        kind: LifecycleKind::Opened,
        rect: rect(20, 10, 16, 8),
    };
    let events = [event; 40];
    let step = WindowStepInput {
        events: &events,
        ..available(&[])
    };
    disabled.step(16, &available(&[]));
    disabled.step(16, &step);
    assert_eq!(disabled.live_ripples(), 0);
    assert_eq!(disabled.apply(&input, false, BIG).unwrap(), input);

    let mut state =
        WindowReactions::new(off.with_lifecycle_ripple(true), input.grid(), BIG).unwrap();
    state.step(16, &available(&[]));
    state.step(16, &step);
    assert_eq!(state.live_ripples(), WINDOW_REACTIONS_MAX_RIPPLES);
    assert_eq!(
        state.stats().events_dropped,
        (40 - WINDOW_REACTIONS_MAX_EVENTS_PER_STEP) as u64
    );
    state.step(200, &available(&[]));
    assert_ne!(state.apply(&input, false, BIG).unwrap(), input);
    assert_eq!(state.apply(&input, true, BIG).unwrap(), input);
    state.step(600, &available(&[]));
    assert_eq!(state.live_ripples(), 0);
    assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
}

#[test]
fn focus_mood_uses_focus_state_and_fades() {
    let input = fixture(8, 4);
    let config = cfg("none", 2, 2.0, 200).with_focus_mood(true);
    let mut state = WindowReactions::new(config, input.grid(), BIG).unwrap();
    let focused = WindowStepInput {
        focused: Some(true),
        ..available(&[])
    };
    let blurred = WindowStepInput {
        focused: Some(false),
        ..available(&[])
    };
    state.step(16, &focused);
    assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
    state.step(300, &blurred);
    let dimmed = state.apply(&input, false, BIG).unwrap();
    for (a, b) in input.cells().iter().zip(dimmed.cells()) {
        assert_eq!(a.ch, b.ch);
        assert!(b.fg[0] <= a.fg[0] && b.bg[2] <= a.bg[2]);
    }
    assert_ne!(dimmed, input);
    state.step(300, &focused);
    assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
    // Unknown focus never dims.
    state.step(300, &available(&[]));
    assert_eq!(state.apply(&input, false, BIG).unwrap(), input);
}

#[test]
fn invalid_rects_grid_mismatch_and_budget_are_rejected_safely() {
    let input = fixture(20, 10);
    let mut state = WindowReactions::new(cfg("avoid", 4, 5.0, 250), input.grid(), BIG).unwrap();
    let bad = [
        win(1, 1, rect(0, 0, 0, 5)),
        win(2, 1, rect(i32::MAX, 0, 5, 5)),
        win(3, 1, rect(0, 0, u32::MAX, 5)),
        WindowObstacle {
            weight_q8: 0,
            ..win(4, 1, rect(0, 0, 5, 5))
        },
        win(5, 1, rect(2, 2, 3, 3)),
        win(5, 1, rect(8, 2, 3, 3)),
    ];
    state.step(16, &available(&bad));
    assert_eq!(state.tracked_windows(), 1);
    assert_eq!(state.stats().invalid_rects, 5);
    assert_eq!(
        state.apply(&fixture(21, 10), false, BIG).unwrap_err(),
        Error::Malformed(MalformedReason::InvalidConfiguration)
    );
    let tiny = Budget::new(20 * 10 * 12, u64::MAX, u64::MAX);
    assert_eq!(
        state.apply(&input, false, tiny).unwrap_err(),
        Error::BudgetExceeded(BudgetKind::FrameBytes)
    );
    // A grid change clears every influence before the first incompatible frame.
    state.set_grid(GridSize::new(21, 10), BIG).unwrap();
    assert_eq!(state.tracked_windows(), 0);
    assert_eq!(
        state.apply(&fixture(21, 10), false, BIG).unwrap(),
        fixture(21, 10)
    );
    assert!(state.set_grid(GridSize::new(0, 0), BIG).is_err());
    assert_eq!(state.grid(), GridSize::new(21, 10));
}

#[test]
fn boundary_fixtures_reproduce_with_pinned_cell_hashes_and_report_cost() {
    let mut report = Vec::new();
    for (columns, rows) in [(4_u32, 4_u32), (240, 68)] {
        let input = fixture(columns, rows);
        for (name, config) in [
            ("none", cfg("none", 2, 0.5, 250)),
            (
                "gentle-avoid",
                WindowReactionsConfig::from_preset("gentle-avoid").unwrap(),
            ),
            ("max-avoid", cfg("avoid", 32, 5.0, 3000)),
            ("max-wake", cfg("wake", 32, 5.0, 3000)),
            ("max-glow", cfg("edge-glow", 32, 5.0, 3000)),
            ("min-avoid", cfg("avoid", 0, 0.001, 0)),
            (
                "all",
                cfg("wake", 32, 5.0, 3000)
                    .with_lifecycle_ripple(true)
                    .with_focus_mood(true),
            ),
        ] {
            let run = || {
                let mut state = WindowReactions::new(config, input.grid(), BIG).unwrap();
                let mut hash = 0xcbf2_9ce4_8422_2325_u64;
                let mut timings = Vec::new();
                for step in 0..600_i32 {
                    let r = rect(
                        -4 + (step % 50),
                        -3 + (step % 30),
                        6 + (step % 9) as u32,
                        5 + (step % 4) as u32,
                    );
                    let windows = [
                        win(1, 1, r),
                        win(2, 1 + (step / 200) as u32, rect(step % 7, 1, 3, 3)),
                    ];
                    let events = [WindowLifecycleEvent {
                        kind: LifecycleKind::Opened,
                        rect: r,
                    }];
                    let input_step = WindowStepInput {
                        feed: if step % 150 == 149 {
                            WindowFeed::Unavailable
                        } else {
                            WindowFeed::Available
                        },
                        windows: &windows,
                        events: if step % 40 == 0 { &events } else { &[] },
                        focused: Some(step % 100 < 50),
                        workspace_changed: step == 300,
                    };
                    let began = Instant::now();
                    state.step(16, &input_step);
                    let out = state.apply(&input, false, BIG).unwrap();
                    timings.push(began.elapsed());
                    assert_eq!(out.grid(), input.grid());
                    for cell in out.cells() {
                        assert!(cell.ch == ' ' || cell.ch.is_ascii_uppercase());
                    }
                    hash = (hash ^ out.content_hash()).wrapping_mul(0x0000_0100_0000_01b3);
                }
                (hash, timings, state.retained_bytes())
            };
            let (first, mut timings, retained) = run();
            let (second, _, _) = run();
            assert_eq!(first, second, "{name} {columns}x{rows} is reproducible");
            let key = format!("{name} {columns}x{rows}");
            let pinned = PINNED_HASHES.iter().find(|(k, _)| *k == key).unwrap().1;
            assert_eq!(first, pinned, "{key} cell hash drifted");
            if name == "none" {
                assert_eq!(retained, 0);
            }
            assert!(
                config.resource_bytes(input.grid().cell_count())
                    <= input.grid().cell_count() * WINDOW_REACTIONS_MAX_BYTES_PER_CELL
            );
            timings.sort();
            report.push(format!(
                "{name} {columns}x{rows} hash={first:016x} retained={retained} p50={:?} p95={:?}",
                timings[timings.len() / 2],
                timings[timings.len() * 95 / 100]
            ));
        }
    }
    for line in &report {
        println!("{line}");
    }
}
