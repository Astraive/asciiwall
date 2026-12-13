//! FX-013 transition kernel contracts: determinism, bounds, atlas-safe blending.

#![allow(clippy::chunks_exact_to_as_chunks)]

use ascii_render::transitions::*;

fn solid(w: u32, h: u32, c: [u8; 4]) -> Frame {
    Frame::solid(w, h, c).unwrap()
}

fn digest(f: &Frame) -> u64 {
    f.pixels().iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
    })
}

#[test]
fn all_eight_families_hit_endpoints_and_are_deterministic() {
    let (w, h) = (64, 64);
    let old = solid(w, h, [200, 0, 0, 255]);
    let new = solid(w, h, [0, 0, 200, 255]);
    for kind in TransitionKind::ALL {
        let p = TransitionParams::new(kind, 7).with_cell(4, 8).unwrap();
        let start = blend(&p, Some(&old), Some(&new), w, h, 0).unwrap();
        let end = blend(&p, Some(&old), Some(&new), w, h, 350).unwrap();
        assert_eq!(start, old, "{kind:?} t=0 must show only the outgoing frame");
        assert_eq!(
            end, new,
            "{kind:?} completion must show only the incoming frame"
        );
        let mid_a = blend(&p, Some(&old), Some(&new), w, h, 175).unwrap();
        let mid_b = blend(&p, Some(&old), Some(&new), w, h, 175).unwrap();
        assert_eq!(digest(&mid_a), digest(&mid_b), "{kind:?} deterministic");
        assert_ne!(mid_a, old, "{kind:?} midpoint differs from start");
        assert_ne!(mid_a, new, "{kind:?} midpoint differs from end");
    }
}

#[test]
fn seed_changes_random_kernels_only() {
    let (w, h) = (64, 64);
    let old = solid(w, h, [200, 0, 0, 255]);
    let new = solid(w, h, [0, 0, 200, 255]);
    let mid = |kind, seed| {
        let p = TransitionParams::new(kind, seed).with_cell(4, 8).unwrap();
        blend(&p, Some(&old), Some(&new), w, h, 175).unwrap()
    };
    assert_ne!(
        mid(TransitionKind::RandomReveal, 1),
        mid(TransitionKind::RandomReveal, 2)
    );
    assert_ne!(
        mid(TransitionKind::NoiseDissolve, 1),
        mid(TransitionKind::NoiseDissolve, 2)
    );
    assert_eq!(
        mid(TransitionKind::OrderedDissolve, 1),
        mid(TransitionKind::OrderedDissolve, 2)
    );
}

#[test]
fn duration_easing_and_direction_bounds() {
    for easing in [
        Easing::Linear,
        Easing::EaseIn,
        Easing::EaseOut,
        Easing::EaseInOut,
    ] {
        assert_eq!(easing.apply(0), 0);
        assert_eq!(easing.apply(65_536), 65_536);
        let mut last = 0;
        for t in (0..=65_536).step_by(257) {
            let v = easing.apply(t);
            assert!(v >= last, "{easing:?} monotonic");
            last = v;
        }
        for ms in [0u32, 350, 5000] {
            let p = TransitionParams::new(TransitionKind::Fade, 1)
                .with_duration_ms(ms)
                .unwrap()
                .with_easing(easing);
            assert_eq!(p.progress(u64::from(ms)), 65_536);
            assert_eq!(p.progress(u64::from(ms) + 10_000), 65_536);
            if ms > 0 {
                assert_eq!(p.progress(0), 0);
            }
        }
    }
    assert_eq!(
        TransitionParams::new(TransitionKind::Fade, 1).with_duration_ms(5001),
        Err(TransitionError::DurationOutOfRange)
    );
    let old = solid(32, 32, [255, 0, 0, 255]);
    let new = solid(32, 32, [0, 255, 0, 255]);
    for dir in [
        Direction::LeftToRight,
        Direction::RightToLeft,
        Direction::TopToBottom,
        Direction::BottomToTop,
    ] {
        for kind in [
            TransitionKind::Scanline,
            TransitionKind::Cascade,
            TransitionKind::Radial,
        ] {
            for ms in [0u32, 350, 5000] {
                let p = TransitionParams::new(kind, 3)
                    .with_duration_ms(ms)
                    .unwrap()
                    .with_direction(dir)
                    .with_cell(4, 4)
                    .unwrap();
                assert_eq!(
                    blend(&p, Some(&old), Some(&new), 32, 32, 0)
                        .unwrap()
                        .pixels()
                        .len(),
                    32 * 32 * 4
                );
                assert_eq!(
                    blend(&p, Some(&old), Some(&new), 32, 32, u64::from(ms)).unwrap(),
                    new
                );
            }
        }
    }
}

#[test]
fn zero_duration_is_immediate_without_division() {
    let old = solid(8, 8, [1, 2, 3, 255]);
    let new = solid(8, 8, [9, 9, 9, 255]);
    let p = TransitionParams::new(TransitionKind::Scanline, 0)
        .with_duration_ms(0)
        .unwrap();
    assert_eq!(blend(&p, Some(&old), Some(&new), 8, 8, 0).unwrap(), new);
}

#[test]
fn scanline_direction_orders_the_reveal() {
    let old = solid(32, 32, [255, 0, 0, 255]);
    let new = solid(32, 32, [0, 255, 0, 255]);
    let p = TransitionParams::new(TransitionKind::Scanline, 0)
        .with_easing(Easing::Linear)
        .with_cell(1, 1)
        .unwrap();
    let ltr = blend(&p, Some(&old), Some(&new), 32, 32, 175).unwrap();
    let rtl = blend(
        &p.with_direction(Direction::RightToLeft),
        Some(&old),
        Some(&new),
        32,
        32,
        175,
    )
    .unwrap();
    let px = |f: &Frame, x: usize| f.pixels()[x * 4 + 1];
    assert_eq!(px(&ltr, 0), 255);
    assert_eq!(px(&ltr, 31), 0);
    assert_eq!(px(&rtl, 0), 0);
    assert_eq!(px(&rtl, 31), 255);
}

#[test]
fn different_grids_and_fonts_blend_at_the_render_layer() {
    // "rain" at 160 columns font A -> video/320 columns font B: only final pixels cross over.
    let a = solid(160 * 8, 90 * 16 / 8, [0, 80, 0, 255]);
    let b = solid(320 * 4, 90 * 16 / 4, [30, 30, 220, 255]);
    let p = TransitionParams::new(TransitionKind::Cascade, 11)
        .with_cell(8, 16)
        .unwrap();
    for ms in [0u64, 100, 175, 350] {
        let out = blend(&p, Some(&a), Some(&b), 1280, 360, ms).unwrap();
        for px in out.pixels().chunks_exact(4) {
            assert_eq!(px[3], 255);
            assert!(
                (0..=30).contains(&px[0])
                    && (30..=80).contains(&px[1])
                    && (0..=220).contains(&px[2]),
                "only a blend of the two sources"
            );
        }
    }
    let from = GridSignature {
        columns: 160,
        rows: 45,
        font: 1,
    };
    let to = GridSignature {
        columns: 320,
        rows: 90,
        font: 2,
    };
    assert_eq!(
        check_cell_morph(from, to, true),
        Err(TransitionError::IncompatibleMorph)
    );
    let same_grid_other_font = GridSignature {
        columns: 160,
        rows: 45,
        font: 2,
    };
    assert_eq!(
        check_cell_morph(from, same_grid_other_font, false),
        Err(TransitionError::IncompatibleMorph)
    );
    assert!(check_cell_morph(from, same_grid_other_font, true).is_ok());
    assert!(check_cell_morph(from, from, false).is_ok());
}

#[test]
fn absent_layers_are_transparent_or_background_never_forced_black() {
    let new = solid(16, 16, [255, 255, 255, 255]);
    let p = TransitionParams::new(TransitionKind::Fade, 0).with_easing(Easing::Linear);
    let entrance = blend(&p, None, Some(&new), 16, 16, 0).unwrap();
    assert!(entrance.pixels().chunks_exact(4).all(|p| p == [0, 0, 0, 0]));
    let exit = blend(&p, Some(&new), None, 16, 16, 350).unwrap();
    assert!(
        exit.pixels().chunks_exact(4).all(|p| p == [0, 0, 0, 0]),
        "alpha 0 reveals the desktop"
    );
    let bg = p.with_background([10, 20, 30, 255]);
    let entrance = blend(&bg, None, Some(&new), 16, 16, 0).unwrap();
    assert_eq!(&entrance.pixels()[..4], &[10, 20, 30, 255]);
}

#[test]
fn motion_policy_and_registry_mapping() {
    let g = TransitionParams::new(TransitionKind::Glitch, 0);
    let reduced = g.with_policy(MotionPolicy::Reduced);
    assert_eq!(reduced.kind(), TransitionKind::Fade);
    assert_eq!(reduced.duration_ms(), 150);
    let zero = g
        .with_duration_ms(0)
        .unwrap()
        .with_policy(MotionPolicy::Reduced);
    assert_eq!(zero.duration_ms(), 0);
    assert_eq!(
        g.with_policy(MotionPolicy::Safe).kind(),
        TransitionKind::Fade
    );
    assert_eq!(
        TransitionParams::new(TransitionKind::Radial, 0)
            .with_policy(MotionPolicy::Safe)
            .kind(),
        TransitionKind::Radial
    );
    assert_eq!(
        TransitionKind::from_setting("none", DissolveVariant::Ordered),
        Ok(None)
    );
    assert_eq!(
        TransitionKind::from_setting("dissolve", DissolveVariant::Noise),
        Ok(Some(TransitionKind::NoiseDissolve))
    );
    assert_eq!(
        TransitionKind::from_setting("surprise", DissolveVariant::Ordered),
        Err(TransitionError::UnknownSetting)
    );
}

#[test]
fn export_at_24_and_60_fps_agrees_at_shared_timestamps() {
    let old = solid(32, 32, [255, 0, 0, 255]);
    let new = solid(32, 32, [0, 0, 255, 255]);
    let p = TransitionParams::new(TransitionKind::NoiseDissolve, 99)
        .with_duration_ms(1000)
        .unwrap();
    // 24 and 60 FPS share every multiple of 500 ms (frame 12k vs 30k).
    for k in 0..=2u64 {
        let t24 = bake_time_ms(24, 12 * k).unwrap();
        let t60 = bake_time_ms(60, 30 * k).unwrap();
        assert_eq!(t24, t60);
        let a = blend(&p, Some(&old), Some(&new), 32, 32, t24).unwrap();
        let b = blend(&p, Some(&old), Some(&new), 32, 32, t60).unwrap();
        assert_eq!(a, b);
    }
    assert_eq!(bake_time_ms(0, 3), None);
}

#[test]
fn invalid_frames_are_rejected() {
    assert_eq!(Frame::new(0, 4, vec![]), Err(TransitionError::InvalidFrame));
    assert_eq!(
        Frame::new(2, 2, vec![0; 3]),
        Err(TransitionError::InvalidFrame)
    );
    assert_eq!(
        Frame::solid(u32::MAX, 2, [0; 4]),
        Err(TransitionError::InvalidFrame)
    );
    let p = TransitionParams::new(TransitionKind::Fade, 0);
    assert!(blend(&p, None, None, 0, 4, 0).is_err());
    assert_eq!(p.with_cell(0, 1), Err(TransitionError::InvalidCell));
    assert_eq!(overlap_bytes((10, 10), (20, 10), (10, 10)), 400 + 800 + 400);
}
