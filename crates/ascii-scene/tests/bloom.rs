use std::time::Instant;

use ascii_core::{Budget, BudgetKind, Error};
use ascii_scene::{
    BLOOM_DESCRIPTOR, BLOOM_PRESETS, BloomCapability, BloomConfig, BloomDisposition, BloomPlan,
    BloomState, MAX_BLOOM_LEVELS,
};

const BIG: Budget = Budget::new(1 << 30, 1 << 30, 1 << 40);

fn fixture(w: u32, h: u32) -> Vec<u8> {
    let mut px = Vec::new();
    for i in 0..(w * h) {
        let (x, y) = (i % w, i / w);
        let bright = (x + y) % 5 == 0;
        let v = if bright {
            250
        } else {
            u8::try_from((x * 7 + y * 3) % 90).unwrap()
        };
        px.extend_from_slice(&[v, v, v / 2, 255]);
    }
    px
}

fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn plan(config: BloomConfig, w: u32, h: u32, levels: u8, budget: Budget) -> BloomPlan {
    BloomPlan::negotiate(config, BloomCapability::Supported, w, h, levels, budget).unwrap()
}

#[test]
fn off_baseline_allocates_nothing_and_is_identity() {
    for (w, h) in [(4, 4), (240, 68)] {
        let src = fixture(w, h);
        let mut px = src.clone();
        let mut state = BloomState::new();
        let off = BloomConfig::off();
        let p = plan(off, w, h, 3, BIG);
        assert_eq!(p.disposition(), BloomDisposition::Inactive);
        assert_eq!(p.target_bytes(), 0);
        state.apply(&mut px, off, p).unwrap();
        assert_eq!(px, src);
        assert_eq!(state.allocated_bytes(), 0);
        // Zero strength is identity even when enabled.
        let zero = BloomConfig::new(true, 0.0).unwrap();
        let p = plan(zero, w, h, 3, BIG);
        state.apply(&mut px, zero, p).unwrap();
        assert_eq!((px, state.allocated_bytes()), (src, 0));
    }
}

#[test]
fn invalid_configs_are_rejected_before_allocation() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01, 2.01] {
        assert!(BloomConfig::new(true, bad).is_err(), "{bad}");
    }
    assert!(BloomConfig::new(true, 0.0).is_ok());
    assert!(BloomConfig::new(true, 2.0).is_ok());
    let c = BloomConfig::subtle();
    for (w, h, l) in [
        (0, 4, 1),
        (4, 0, 1),
        (4, 4, 0),
        (4, 4, MAX_BLOOM_LEVELS + 1),
        (20_000, 4, 1),
    ] {
        assert!(BloomPlan::negotiate(c, BloomCapability::Supported, w, h, l, BIG).is_err());
    }
    let mut state = BloomState::new();
    let mut px = vec![0; 10];
    let p = plan(c, 4, 4, 2, BIG);
    assert!(state.apply(&mut px, c, p).is_err(), "wrong buffer length");
}

#[test]
fn unsupported_presenter_is_disclosed_not_advertised() {
    let p = BloomPlan::negotiate(
        BloomConfig::subtle(),
        BloomCapability::Unsupported,
        240,
        68,
        3,
        BIG,
    )
    .unwrap();
    assert_eq!(p.disposition(), BloomDisposition::Unsupported);
    assert_eq!(p.target_bytes(), 0);
    let src = fixture(240, 68);
    let mut px = src.clone();
    let mut state = BloomState::new();
    state.apply(&mut px, BloomConfig::subtle(), p).unwrap();
    assert_eq!(px, src);
    assert_eq!(state.allocated_bytes(), 0);
}

#[test]
fn effective_policy_disables_without_mutating_strength() {
    let c = BloomConfig::new(true, 1.5).unwrap();
    for (rm, pol) in [(true, false), (false, true), (true, true)] {
        let e = c.effective(rm, pol);
        assert!(e.is_identity());
        assert_eq!(e.weight_q8(), c.weight_q8());
    }
    assert_eq!(c.effective(false, false), c);
}

#[test]
fn budget_exceeding_target_steps_down_or_rejects_before_allocation() {
    let c = BloomConfig::subtle();
    let full = plan(c, 240, 68, 4, BIG);
    assert_eq!(full.levels(), 4);
    // Frame-bytes budget just below the 4-level cost forces a cheaper profile.
    let tight = Budget::new(full.target_bytes() - 1, 1 << 30, 1 << 40);
    let cheaper = plan(c, 240, 68, 4, tight);
    assert!(cheaper.levels() < 4 && cheaper.target_bytes() < full.target_bytes());
    assert!(cheaper.target_bytes() <= tight.max_frame_bytes());
    // Nothing fits.
    let none = Budget::new(16, 1 << 30, 1 << 40);
    assert_eq!(
        BloomPlan::negotiate(c, BloomCapability::Supported, 240, 68, 4, none),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    let tiny_raster = Budget::new(1 << 30, 100, 1 << 40);
    assert_eq!(
        BloomPlan::negotiate(c, BloomCapability::Supported, 240, 68, 1, tiny_raster),
        Err(Error::BudgetExceeded(BudgetKind::RasterBytes))
    );
    let no_work = Budget::new(1 << 30, 1 << 30, 10);
    assert_eq!(
        BloomPlan::negotiate(c, BloomCapability::Supported, 240, 68, 1, no_work),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    // Identity configs never fail on budget.
    assert!(
        BloomPlan::negotiate(
            BloomConfig::off(),
            BloomCapability::Supported,
            240,
            68,
            4,
            none
        )
        .is_ok()
    );
}

#[test]
fn disabling_releases_all_bloom_targets() {
    let (w, h) = (240, 68);
    let c = BloomConfig::subtle();
    let p = plan(c, w, h, 3, BIG);
    let mut state = BloomState::new();
    let mut px = fixture(w, h);
    state.apply(&mut px, c, p).unwrap();
    assert_eq!(state.allocated_bytes() as u64, p.target_bytes());
    let mut again = px.clone();
    state
        .apply(
            &mut again,
            BloomConfig::off(),
            plan(BloomConfig::off(), w, h, 3, BIG),
        )
        .unwrap();
    assert_eq!(state.allocated_bytes(), 0);
    assert_eq!(again, px);
}

#[test]
fn bloom_brightens_neighbors_preserves_alpha_and_clamps() {
    let (w, h) = (16, 16);
    let mut px = vec![0_u8; (w * h * 4) as usize];
    for p in px.chunks_mut(4) {
        p[3] = 200;
    }
    let center = (8 * w + 8) as usize * 4;
    px[center..center + 3].copy_from_slice(&[255, 255, 255]);
    let src = px.clone();
    let c = BloomConfig::new(true, 2.0).unwrap();
    let mut state = BloomState::new();
    state.apply(&mut px, c, plan(c, w, h, 3, BIG)).unwrap();
    let neighbor = (8 * w + 9) as usize * 4;
    assert!(px[neighbor] > src[neighbor], "glow spreads to neighbours");
    assert!(px.chunks(4).all(|p| p[3] == 200), "alpha preserved");
    assert!(
        px.chunks(4).zip(src.chunks(4)).all(|(a, b)| a[0] >= b[0]),
        "never darkens"
    );
    // Dark image: bright pass yields nothing, so identity output.
    let dark = vec![10_u8; (w * h * 4) as usize];
    let mut d = dark.clone();
    state.apply(&mut d, c, plan(c, w, h, 3, BIG)).unwrap();
    assert_eq!(d, dark);
}

#[test]
fn degenerate_one_pixel_and_odd_sizes_stay_in_bounds() {
    let c = BloomConfig::new(true, 2.0).unwrap();
    for (w, h) in [(1, 1), (1, 7), (7, 1), (3, 5)] {
        let mut px = vec![255_u8; (w * h * 4) as usize];
        let mut state = BloomState::new();
        state.apply(&mut px, c, plan(c, w, h, 4, BIG)).unwrap();
        assert_eq!(px.len(), (w * h * 4) as usize);
    }
}

#[test]
fn deterministic_for_600_steps_and_records_cost() {
    let mut evidence = Vec::new();
    for (w, h) in [(4, 4), (240, 68)] {
        let src = fixture(w, h);
        for (name, c) in [
            ("subtle", BloomConfig::subtle()),
            ("max", BloomConfig::new(true, 2.0).unwrap()),
        ] {
            let p = plan(c, w, h, 3, BIG);
            let mut state = BloomState::new();
            let mut first = None;
            let mut times = Vec::new();
            for _ in 0..600 {
                let mut px = src.clone();
                let t = Instant::now();
                state.apply(&mut px, c, p).unwrap();
                times.push(t.elapsed().as_micros());
                let h = hash(&px);
                assert_eq!(*first.get_or_insert(h), h);
                assert_eq!(
                    state.allocated_bytes() as u64,
                    p.target_bytes(),
                    "reuse, no growth"
                );
            }
            times.sort_unstable();
            evidence.push(format!(
                "{w}x{h} {name}: extra_bytes={} p50={}us p95={}us backend=cpu-reference hash={:016x}",
                p.target_bytes(),
                times[300],
                times[569],
                first.unwrap()
            ));
        }
    }
    println!("{}", evidence.join("\n"));
}

#[test]
fn descriptors_and_presets() {
    assert_eq!(
        (
            BLOOM_DESCRIPTOR.requires_presenter_capability,
            BLOOM_DESCRIPTOR.allocates_history
        ),
        (true, false)
    );
    assert_eq!(BLOOM_PRESETS[0].id, "off");
    assert!(!BloomConfig::from_preset("off").unwrap().enabled());
    assert_eq!(
        BloomConfig::from_preset("subtle").unwrap(),
        BloomConfig::subtle()
    );
    assert!(BloomConfig::from_preset("nope").is_none());
    assert_eq!(BloomConfig::subtle(), BloomConfig::new(true, 0.2).unwrap());
    assert_eq!(BloomConfig::off(), BloomConfig::new(false, 0.2).unwrap());
}
