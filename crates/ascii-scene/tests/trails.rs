use std::time::Instant;

use ascii_core::{Budget, CancellationToken, GridSize};
use ascii_package::{Scene, SceneEdge, SceneNode, SolidParams, TrailsParams};
use ascii_scene::{
    CacheContext, CharCell, CharFrame, ExecutionContext, MAX_DECAY_STEPS,
    MAX_POINTER_TRAIL_CAPACITY, NoSources, PointerTrail, PointerTrailConfig, SceneExecutor,
    TrailConfig, TrailState, TrailTag, compile_scene, millis_for_step, step_at,
};

fn grid(columns: u32, rows: u32) -> GridSize {
    GridSize::new(columns, rows)
}

fn tag(grid: GridSize) -> TrailTag {
    TrailTag {
        source_generation: 1,
        grid,
        font_fingerprint: 7,
        timeline_epoch: 0,
    }
}

fn lit(ch: char, alpha: u8) -> CharCell {
    CharCell {
        ch,
        fg: [200, 100, 50, alpha],
        bg: [0, 0, 0, 0],
    }
}

/// Frame with a single lit cell at index 0 and everything else blank.
fn single(grid: GridSize, alpha: u8) -> CharFrame {
    let mut cells = vec![CharCell::BLANK; grid.cell_count() as usize];
    cells[0] = lit('#', alpha);
    CharFrame::try_new(grid, cells).unwrap()
}

fn blank(grid: GridSize) -> CharFrame {
    CharFrame::try_new(grid, vec![CharCell::BLANK; grid.cell_count() as usize]).unwrap()
}

fn lit_cells(frame: &CharFrame) -> usize {
    frame
        .cells()
        .iter()
        .filter(|cell| cell.fg[3] > 0 || cell.bg[3] > 0)
        .count()
}

fn reference(alpha: u8, decay_q16: u64, steps: u64) -> u8 {
    let mut value = u64::from(alpha);
    for _ in 0..steps {
        value = (value * decay_q16) >> 16;
    }
    value as u8
}

#[test]
fn decay_endpoints_match_reference_recurrence() {
    let g = grid(4, 4);
    for decay in [0.0_f64, 0.5, 0.8, 0.99] {
        let config = TrailConfig::new(true, decay).unwrap();
        let q16 = u64::from(config.decay_q16());
        let mut state = TrailState::new(config);
        state.apply(&single(g, 255), tag(g), 0);
        for step in 1..=300_u64 {
            let out = state.apply(&blank(g), tag(g), millis_for_step(step));
            assert_eq!(
                out.cells()[0].fg[3],
                reference(255, q16, step),
                "decay {decay} step {step}"
            );
        }
    }
}

#[test]
fn decay_is_frame_rate_independent_and_never_immortal() {
    let g = grid(2, 2);
    let config = TrailConfig::new(true, 0.99).unwrap();
    let mut fast = TrailState::new(config);
    let mut slow = TrailState::new(config);
    fast.apply(&single(g, 255), tag(g), 0);
    slow.apply(&single(g, 255), tag(g), 0);
    let mut fast_out = blank(g);
    for step in 1..=120_u64 {
        fast_out = fast.apply(&blank(g), tag(g), millis_for_step(step));
    }
    let slow_out = slow.apply(&blank(g), tag(g), millis_for_step(120));
    assert_eq!(fast_out, slow_out);
    // Even alpha 1 expires with the strongest legal decay.
    let mut state = TrailState::new(config);
    state.apply(&single(g, 1), tag(g), 0);
    let out = state.apply(&blank(g), tag(g), millis_for_step(1));
    assert_eq!(lit_cells(&out), 0);
    // Expired trails contribute no cells.
    let mut state = TrailState::new(TrailConfig::soft());
    state.apply(&single(g, 255), tag(g), 0);
    let out = state.apply(&blank(g), tag(g), millis_for_step(MAX_DECAY_STEPS + 5));
    assert_eq!(lit_cells(&out), 0);
    assert_eq!(step_at(millis_for_step(77)), 77);
}

#[test]
fn background_alpha_also_expires() {
    let g = grid(2, 1);
    let mut cells = vec![CharCell::BLANK; 2];
    cells[0] = CharCell {
        ch: ' ',
        fg: [0, 0, 0, 0],
        bg: [9, 9, 9, 255],
    };
    let frame = CharFrame::try_new(g, cells).unwrap();
    let mut state = TrailState::new(TrailConfig::soft());
    state.apply(&frame, tag(g), 0);
    let mut last = frame;
    for step in 1..=200_u64 {
        last = state.apply(&blank(g), tag(g), millis_for_step(step));
    }
    assert_eq!(lit_cells(&last), 0);
}

#[test]
fn incompatible_tags_clear_history_before_the_first_frame() {
    let g = grid(4, 4);
    let base = tag(g);
    let changes = [
        TrailTag {
            source_generation: 2,
            ..base
        },
        TrailTag {
            font_fingerprint: 8,
            ..base
        },
        TrailTag {
            timeline_epoch: 1,
            ..base
        },
        TrailTag {
            grid: grid(5, 4),
            ..base
        },
    ];
    for changed in changes {
        let mut state = TrailState::new(TrailConfig::soft());
        state.apply(&single(g, 255), base, 0);
        let out = state.apply(&blank(changed.grid), changed, millis_for_step(1));
        assert_eq!(lit_cells(&out), 0, "{changed:?}");
    }
    // Time moving backwards (seek) also clears.
    let mut state = TrailState::new(TrailConfig::soft());
    state.apply(&single(g, 255), base, millis_for_step(100));
    let out = state.apply(&blank(g), base, millis_for_step(10));
    assert_eq!(lit_cells(&out), 0);
}

#[test]
fn lock_clears_history_and_resume_leaves_no_trace() {
    let g = grid(4, 4);
    let mut state = TrailState::new(TrailConfig::soft());
    state.apply(&single(g, 255), tag(g), 0);
    assert!(state.has_history());
    state.clear();
    assert!(!state.has_history());
    assert_eq!(state.history_bytes(), 0);
    let out = state.apply(&blank(g), tag(g), millis_for_step(1));
    assert_eq!(lit_cells(&out), 0);
}

#[test]
fn disabled_zero_and_reduced_motion_are_identity_without_history() {
    let g = grid(4, 4);
    let input = single(g, 255);
    for config in [
        TrailConfig::off(),
        TrailConfig::new(true, 0.0).unwrap(),
        TrailConfig::soft().effective(true),
    ] {
        let mut state = TrailState::new(config);
        assert_eq!(state.apply(&input, tag(g), 0), input);
        assert_eq!(state.apply(&blank(g), tag(g), millis_for_step(1)), blank(g));
        assert!(!state.has_history());
    }
    // Reduced motion does not change the saved decay.
    assert_eq!(
        TrailConfig::soft().effective(true).decay_q16(),
        TrailConfig::soft().decay_q16()
    );
    // Disabling at runtime releases history.
    let mut state = TrailState::new(TrailConfig::soft());
    state.apply(&input, tag(g), 0);
    state.set_config(TrailConfig::off());
    assert!(!state.has_history());
}

#[test]
fn invalid_configuration_is_rejected_before_allocation() {
    for decay in [f64::NAN, f64::INFINITY, -0.1, 0.991, 1.0, 2.0] {
        assert!(TrailConfig::new(true, decay).is_err(), "{decay}");
    }
    assert!(PointerTrailConfig::new(0, 400, 1, 8, 0.5).is_err());
    assert!(PointerTrailConfig::new(MAX_POINTER_TRAIL_CAPACITY + 1, 400, 1, 8, 0.5).is_err());
    assert!(PointerTrailConfig::new(8, 0, 1, 8, 0.5).is_err());
    assert!(PointerTrailConfig::new(8, 400, 0, 8, 0.5).is_err());
    assert!(PointerTrailConfig::new(8, 400, 1, 8, f64::NAN).is_err());
    assert!(PointerTrailConfig::new(8, 400, 1, 8, 1.5).is_err());
}

#[test]
fn pointer_trail_stays_within_ring_capacity_at_1000_hz() {
    let config = PointerTrailConfig::new(32, 2_000, 1, 64, 1.0).unwrap();
    let mut trail = PointerTrail::new(config);
    let allocated = trail.allocated_capacity();
    for ms in 0..5_000_i32 {
        trail.push(ms / 10 % 100, ms / 1000, u64::try_from(ms).unwrap());
        assert!(trail.len() <= 32);
    }
    assert_eq!(trail.allocated_capacity(), allocated);
    assert!(config.max_bytes() <= 32 * 24);
}

#[test]
fn pointer_trail_spacing_teleport_lifetime_and_disabled() {
    let g = grid(40, 10);
    let config = PointerTrailConfig::new(16, 100, 2, 10, 1.0).unwrap();
    let mut trail = PointerTrail::new(config);
    trail.push(0, 0, 0);
    trail.push(1, 0, 1); // closer than spacing: dropped
    trail.push(2, 0, 2);
    assert_eq!(trail.len(), 2);
    trail.push(30, 5, 3); // teleport: interpolation restarts
    assert_eq!(trail.len(), 1);
    // Out-of-bounds and negative samples never write cells.
    trail.push(500, 5, 4);
    trail.push(-5, 5, 5);
    let mut frame = blank(g);
    let written = trail.stamp(&mut frame, 6, '*', [1, 2, 3]);
    assert_eq!(written, 0);
    trail.reset();
    trail.push(3, 3, 10);
    let mut frame = blank(g);
    assert_eq!(trail.stamp(&mut frame, 10, '*', [1, 2, 3]), 1);
    assert_eq!(trail.stamp(&mut frame, 10, '*', [1, 2, 3]), 0); // cell already occupied
    let mut frame = blank(g);
    assert_eq!(trail.stamp(&mut frame, 200, '*', [1, 2, 3]), 0); // expired
    assert!(trail.is_empty());
    // Unsupported glyphs write nothing.
    trail.push(3, 3, 300);
    assert_eq!(trail.stamp(&mut blank(g), 300, '\u{0}', [0; 3]), 0);
    // Disabled trail allocates nothing and ignores samples.
    let mut off = PointerTrail::disabled();
    off.push(1, 1, 0);
    assert_eq!(off.allocated_capacity(), 0);
    assert!(off.is_empty());
    trail.release();
    assert_eq!(trail.allocated_capacity(), 0);
}

fn fixture_hash(columns: u32, rows: u32, config: TrailConfig) -> (u64, usize, Vec<u128>) {
    let g = grid(columns, rows);
    let mut state = TrailState::new(config);
    let mut hash = 0_u64;
    let mut peak = 0;
    let mut timings = Vec::new();
    for step in 0..600_u64 {
        let mut input = blank(g);
        let index = (step as usize * 7) % g.cell_count() as usize;
        let mut cells = input.cells().to_vec();
        cells[index] = lit('@', 255);
        input = CharFrame::try_new(g, cells).unwrap();
        let started = Instant::now();
        let out = state.apply(&input, tag(g), millis_for_step(step));
        timings.push(started.elapsed().as_micros());
        hash = hash.rotate_left(5) ^ out.content_hash();
        peak = peak.max(state.history_bytes());
    }
    timings.sort_unstable();
    (hash, peak, timings)
}

#[test]
fn fixtures_are_reproducible_and_bounded() {
    for (columns, rows) in [(4, 4), (240, 68)] {
        for config in [
            TrailConfig::off(),
            TrailConfig::soft(),
            TrailConfig::new(true, 0.0).unwrap(),
            TrailConfig::new(true, 0.99).unwrap(),
        ] {
            let (first, peak, timings) = fixture_hash(columns, rows, config);
            let (second, _, _) = fixture_hash(columns, rows, config);
            assert_eq!(first, second);
            let cells = usize::try_from(columns * rows).unwrap();
            let frame_bytes = cells * std::mem::size_of::<CharCell>();
            if config.is_identity() {
                assert_eq!(peak, 0);
            } else {
                assert_eq!(peak, frame_bytes);
            }
            // Timing distribution is informational; print for evidence runs (--nocapture).
            println!(
                "fixture {columns}x{rows} decay_q16={} enabled={} peak_bytes={peak} p50_us={} p95_us={}",
                config.decay_q16(),
                config.enabled(),
                timings[timings.len() / 2],
                timings[timings.len() * 95 / 100]
            );
        }
    }
}

fn scene(decay: f64) -> Scene {
    Scene {
        nodes: vec![
            SceneNode::Solid {
                id: "s".into(),
                params: SolidParams {
                    color: "#336699ff".into(),
                },
            },
            SceneNode::Trails {
                id: "t".into(),
                params: TrailsParams { decay },
            },
        ],
        edges: vec![SceneEdge {
            from: "s".into(),
            to: "t".into(),
            slot: 0,
        }],
        output: "t".into(),
        scene_version: "1.0".into(),
        seed: 7,
        controls: Vec::new(),
        program: None,
    }
}

#[test]
fn executor_zero_decay_keeps_no_history_and_lock_clears() {
    let budget = Budget::new(1 << 24, 1 << 24, 1 << 24);
    let cancel = CancellationToken::new();
    let g = grid(4, 3);
    let context = CacheContext {
        grid: g,
        source_generation: 1,
        font_fingerprint: 1,
        timeline_epoch: 0,
    };
    let run = |executor: &mut SceneExecutor, time_millis| {
        executor
            .execute(
                &ExecutionContext {
                    cache: context,
                    time_millis,
                    budget: &budget,
                    cancellation: &cancel,
                },
                &mut NoSources,
            )
            .unwrap()
    };
    let mut zero = SceneExecutor::new(compile_scene(scene(0.0), &budget).unwrap());
    run(&mut zero, 0);
    assert_eq!(zero.retained_frames(), 0);
    assert_eq!(zero.retained_bytes(), 0);

    let mut soft = SceneExecutor::new(compile_scene(scene(0.8), &budget).unwrap());
    run(&mut soft, 0);
    assert_eq!(soft.retained_frames(), 1);
    assert_eq!(soft.retained_bytes(), 12 * std::mem::size_of::<CharCell>());
    soft.lock();
    assert_eq!(soft.retained_frames(), 0);

    // Decay above the v1 limit is rejected at compile time.
    for bad in [0.995, 1.0, f64::NAN, -0.5] {
        assert!(compile_scene(scene(bad), &budget).is_err(), "{bad}");
    }
    assert!(compile_scene(scene(0.99), &budget).is_ok());
}
