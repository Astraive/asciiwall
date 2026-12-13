use ascii_core::{Budget, BudgetKind, Error, GridSize, MalformedReason};
use ascii_scene::{
    CLICK_REACTIONS_DESCRIPTOR, CLICK_REACTIONS_PRESETS, CharCell, CharFrame, ClickEvent,
    ClickMode, ClickReactions, ClickReactionsConfig, ClickReactionsParams, MAX_GLOBAL_PARTICLES,
    NormalizedPoint, PointerFeed,
};

const BIG: Budget = Budget::new(u64::MAX, u64::MAX, u64::MAX);

fn fixture(columns: u32, rows: u32) -> CharFrame {
    let grid = GridSize::new(columns, rows);
    let cells = (0..grid.cell_count())
        .map(|index| CharCell {
            ch: char::from(b'A' + u8::try_from(index % 26).unwrap()),
            fg: [u8::try_from(index % 200).unwrap(), 90, 40, 255],
            bg: [1, 2, 3, 255],
        })
        .collect();
    CharFrame::try_new(grid, cells).unwrap()
}

fn params(mode: ClickMode) -> ClickReactionsParams {
    ClickReactionsParams {
        mode,
        ..ClickReactionsParams::default()
    }
}

fn cfg(mode: ClickMode) -> ClickReactionsConfig {
    ClickReactionsConfig::parse(params(mode)).unwrap()
}

fn click(x: u16, y: u16) -> ClickEvent {
    ClickEvent {
        position: Some(NormalizedPoint::new(x, y)),
        qualified: true,
        wheel: false,
    }
}

fn hash(frame: &CharFrame) -> u64 {
    frame.cells().iter().fold(0xcbf2_9ce4_8422_2325, |h, c| {
        let mut h = h;
        for b in u32::from(c.ch)
            .to_le_bytes()
            .iter()
            .chain(&c.fg)
            .chain(&c.bg)
        {
            h = (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
        }
        h
    })
}

#[test]
fn rejects_malformed_parameters_before_allocation() {
    let bad = Error::Malformed(MalformedReason::InvalidConfiguration);
    let cases: [fn(&mut ClickReactionsParams); 11] = [
        |p| p.radius_cells = 0,
        |p| p.radius_cells = 101,
        |p| p.duration_ms = 49,
        |p| p.duration_ms = 5001,
        |p| p.strength = f64::NAN,
        |p| p.strength = f64::INFINITY,
        |p| p.strength = 3.01,
        |p| p.max_active = 0,
        |p| p.max_active = 65,
        |p| p.cooldown_ms = 2001,
        |p| p.strength = -0.1,
    ];
    for case in cases {
        let mut p = ClickReactionsParams::default();
        case(&mut p);
        assert_eq!(ClickReactionsConfig::parse(p), Err(bad));
    }
    let mut p = ClickReactionsParams::default();
    (
        p.radius_cells,
        p.duration_ms,
        p.strength,
        p.max_active,
        p.cooldown_ms,
    ) = (100, 5000, 3.0, 64, 2000);
    assert!(ClickReactionsConfig::parse(p).is_ok());
}

#[test]
fn defaults_and_presets_match_registry() {
    let d = CLICK_REACTIONS_DESCRIPTOR;
    assert!(!d.is_graph_node);
    assert_eq!(d.default_mode, "none");
    assert!(!d.wheel_default);
    assert!(
        ClickReactionsConfig::from_preset("off")
            .unwrap()
            .is_identity()
    );
    let gentle = ClickReactionsConfig::from_preset("gentle-ripple").unwrap();
    assert_eq!(
        (gentle.mode(), gentle.strength_milli()),
        (ClickMode::Ripple, 600)
    );
    assert!(ClickReactionsConfig::from_preset("missing").is_none());
    for preset in CLICK_REACTIONS_PRESETS {
        assert!(ClickReactionsConfig::from_preset(preset.id).is_some());
        assert!(!preset.tooltip.is_empty());
    }
}

#[test]
fn none_mode_and_idle_are_identity() {
    let input = fixture(40, 20);
    let mut off = ClickReactions::new(cfg(ClickMode::None));
    assert_eq!(off.step(0, PointerFeed::Global, &[click(100, 100)]), 0);
    assert_eq!(off.apply(&input, 10, false, BIG).unwrap(), input);
    let idle = ClickReactions::new(cfg(ClickMode::Ripple));
    assert_eq!(
        idle.apply(&input, 10, false, Budget::new(1, 1, 1)).unwrap(),
        input
    );
}

#[test]
fn every_mode_changes_then_restores_immutable_frame() {
    let input = fixture(60, 30);
    let before = input.clone();
    for mode in [
        ClickMode::Ripple,
        ClickMode::Burst,
        ClickMode::Reveal,
        ClickMode::Pulse,
    ] {
        let mut r = ClickReactions::new(cfg(mode));
        assert_eq!(
            r.step(1000, PointerFeed::Global, &[click(32_768, 32_768)]),
            1
        );
        let mid = r.apply(&input, 1350, false, BIG).unwrap();
        assert_ne!(mid, input, "{mode:?} must alter the frame mid-flight");
        assert_eq!(
            r.apply(&input, 1350, false, BIG).unwrap(),
            mid,
            "pure function"
        );
        assert_eq!(
            r.apply(&input, 1700, false, BIG).unwrap(),
            input,
            "restored at expiry"
        );
        assert_eq!(input, before, "input never mutated");
        r.step(1700, PointerFeed::Global, &[]);
        assert_eq!(r.active_count(), 0);
    }
}

#[test]
fn ripple_moves_whole_cells_only() {
    let input = fixture(60, 30);
    let mut r = ClickReactions::new(cfg(ClickMode::Ripple));
    r.step(0, PointerFeed::Global, &[click(32_768, 32_768)]);
    let out = r.apply(&input, 350, false, BIG).unwrap();
    let source: std::collections::HashSet<_> =
        input.cells().iter().map(|c| (c.ch, c.fg, c.bg)).collect();
    assert!(
        out.cells()
            .iter()
            .all(|c| source.contains(&(c.ch, c.fg, c.bg)))
    );
}

#[test]
fn storm_is_bounded_and_deterministic() {
    let input = fixture(80, 40);
    let run = || {
        let mut r = ClickReactions::new(
            ClickReactionsConfig::parse(ClickReactionsParams {
                cooldown_ms: 0,
                max_active: 8,
                seed: 7,
                ..params(ClickMode::Ripple)
            })
            .unwrap(),
        );
        let storm: Vec<ClickEvent> = (0..500u16).map(|i| click(i * 100, i * 90)).collect();
        for step in 0..40u64 {
            r.step(step * 16, PointerFeed::Global, &storm);
            assert!(r.active_count() <= 8);
        }
        let s = r.stats();
        assert!(s.dropped_capacity > 0 && s.overflow > 0);
        hash(&r.apply(&input, 640, false, BIG).unwrap())
    };
    assert_eq!(run(), run());
}

#[test]
fn cooldown_drops_deterministically() {
    let mut r = ClickReactions::new(cfg(ClickMode::Pulse));
    assert_eq!(
        r.step(1000, PointerFeed::Global, &[click(1, 1), click(2, 2)]),
        1
    );
    assert_eq!(r.step(1030, PointerFeed::Global, &[click(3, 3)]), 0);
    assert_eq!(r.step(1060, PointerFeed::Global, &[click(3, 3)]), 1);
    assert_eq!(r.stats().dropped_cooldown, 2);
}

#[test]
fn burst_particles_are_globally_capped_and_seeded() {
    let mut r = ClickReactions::new(
        ClickReactionsConfig::parse(ClickReactionsParams {
            cooldown_ms: 0,
            max_active: 64,
            strength: 3.0,
            ..params(ClickMode::Burst)
        })
        .unwrap(),
    );
    let storm: Vec<ClickEvent> = (0..32u16).map(|i| click(i * 1000, 500)).collect();
    r.step(0, PointerFeed::Global, &storm);
    r.step(1, PointerFeed::Global, &storm);
    assert!(r.particle_count() <= MAX_GLOBAL_PARTICLES);
    assert!(r.stats().dropped_particles > 0);
    let input = fixture(80, 40);
    let a = r.apply(&input, 300, false, BIG).unwrap();
    let mut other = r.clone();
    assert_eq!(other.apply(&input, 300, false, BIG).unwrap(), a);
    other.reset();
    assert_eq!(other.apply(&input, 300, false, BIG).unwrap(), input);
}

#[test]
fn unqualified_unpositioned_and_wheel_events_never_create() {
    let mut r = ClickReactions::new(cfg(ClickMode::Pulse));
    let unqualified = ClickEvent {
        qualified: false,
        ..click(1, 1)
    };
    let no_pos = ClickEvent {
        position: None,
        ..click(1, 1)
    };
    let wheel = ClickEvent {
        wheel: true,
        ..click(1, 1)
    };
    assert_eq!(
        r.step(0, PointerFeed::Global, &[unqualified, no_pos, wheel]),
        0
    );
    assert_eq!(r.stats().ignored, 3);
    let mut w = ClickReactions::new(
        ClickReactionsConfig::parse(ClickReactionsParams {
            wheel_enabled: true,
            ..params(ClickMode::Pulse)
        })
        .unwrap(),
    );
    assert_eq!(w.step(0, PointerFeed::Global, &[wheel]), 1);
}

#[test]
fn unavailable_feed_passes_through_and_discards_stale_impulses() {
    let input = fixture(40, 20);
    let mut r = ClickReactions::new(cfg(ClickMode::Pulse));
    r.step(0, PointerFeed::Global, &[click(32_768, 32_768)]);
    let generation = r.generation();
    assert_ne!(r.apply(&input, 200, false, BIG).unwrap(), input);
    assert_eq!(r.step(100, PointerFeed::Unavailable, &[click(1, 1)]), 0);
    assert_eq!(r.generation(), generation + 1);
    assert_eq!(r.apply(&input, 200, false, BIG).unwrap(), input);
    // Preview-only synthetic events work without global capture and are counted separately.
    assert_eq!(r.step(500, PointerFeed::PreviewOnly, &[click(5, 5)]), 1);
    assert_eq!(r.stats().preview_created, 1);
}

#[test]
fn reduced_motion_is_a_capped_no_flash_pulse() {
    let input = fixture(60, 30);
    let mut r = ClickReactions::new(
        ClickReactionsConfig::parse(ClickReactionsParams {
            strength: 3.0,
            duration_ms: 2000,
            ..params(ClickMode::Burst)
        })
        .unwrap(),
    );
    r.step(0, PointerFeed::Global, &[click(32_768, 32_768)]);
    let glyphs = |f: &CharFrame| f.cells().iter().map(|c| c.ch).collect::<Vec<_>>();
    // Glyphs never change under reduced motion, only foreground color, and it ends by 400 ms.
    let mut previous_delta = 0i64;
    let mut rising = true;
    for t in (0..400u64).step_by(20) {
        let out = r.apply(&input, t, true, BIG).unwrap();
        assert_eq!(glyphs(&out), glyphs(&input));
        let delta: i64 = out
            .cells()
            .iter()
            .zip(input.cells())
            .map(|(a, b)| {
                (0..3)
                    .map(|c| (i64::from(a.fg[c]) - i64::from(b.fg[c])).abs())
                    .sum::<i64>()
            })
            .sum();
        // Single rise then single fall: no alternation.
        if delta < previous_delta {
            rising = false;
        }
        assert!(rising || delta <= previous_delta, "pulse must not flicker");
        previous_delta = delta;
    }
    assert_eq!(r.apply(&input, 400, true, BIG).unwrap(), input);
}

#[test]
fn budget_is_checked_before_allocation() {
    let input = fixture(40, 20);
    let mut r = ClickReactions::new(cfg(ClickMode::Ripple));
    r.step(0, PointerFeed::Global, &[click(32_768, 32_768)]);
    let need = r.apply(&input, 100, false, BIG).map(|_| ());
    assert!(need.is_ok());
    assert_eq!(
        r.apply(
            &input,
            100,
            false,
            Budget::new(800 * 24 - 1, u64::MAX, u64::MAX)
        ),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
}

#[test]
fn fixture_golden_hashes_on_edge_grids() {
    // Order: ripple, burst, reveal, pulse; click at (60000, 5000) Q16, t = 300 ms into 700 ms.
    let golden: [((u32, u32), [u64; 4]); 4] = [
        (
            (4, 4),
            [
                0xfe7d_0540_c5dd_e5d5,
                0x5b74_3dbd_8603_6509,
                0xfe7d_0540_c5dd_e5d5,
                0xd986_6f73_ea74_8030,
            ],
        ),
        (
            (240, 68),
            [
                0xd1c1_ce62_c149_4b95,
                0x948f_31ab_ff1d_26cf,
                0x5fef_1eb6_a43b_602d,
                0xfa26_a727_3a0f_41f2,
            ],
        ),
        (
            (1, 1),
            [
                0xd1de_dc57_b69e_b776,
                0xd1de_dc57_b69e_b776,
                0xd1de_dc57_b69e_b776,
                0x717c_70c4_26f1_ab1d,
            ],
        ),
        (
            (1, 9),
            [
                0x8888_e6cd_f00e_03d2,
                0xef09_8051_e241_1927,
                0xd06c_0022_f766_d837,
                0x9e65_37c5_b175_b764,
            ],
        ),
    ];
    for ((c, rws), expected) in golden {
        let input = fixture(c, rws);
        let mut hashes = [0u64; 4];
        for (slot, mode) in hashes.iter_mut().zip([
            ClickMode::Ripple,
            ClickMode::Burst,
            ClickMode::Reveal,
            ClickMode::Pulse,
        ]) {
            let mut r = ClickReactions::new(cfg(mode));
            r.step(0, PointerFeed::Global, &[click(60_000, 5_000)]);
            *slot = hash(&r.apply(&input, 300, false, BIG).unwrap());
        }
        assert_eq!(hashes, expected, "{c}x{rws}");
    }
}
