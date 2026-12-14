use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{Budget, BudgetKind, CancellationToken, Error, GridSize, MalformedReason};
use ascii_scene::{
    CharCell, CharFrame, MAX_PARTICLES, PARTICLE_OVERLAY_DESCRIPTOR, PARTICLE_OVERLAY_PRESETS,
    ParticleOverlayConfig, ParticleOverlayLookup, apply_particle_overlay, live_particles,
};

#[allow(dead_code)]
mod fonts {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

const BIG: Budget = Budget::new(u64::MAX, u64::MAX, u64::MAX);

fn table(narrow_b: bool) -> GlyphTable {
    build_glyph_table(
        &fonts::synthetic_font(narrow_b),
        &GlyphRepertoire::new("BA ").unwrap(),
        &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
        &Budget::new(1_000_000, 1_000_000, 1_000_000),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn fixture(columns: u32, rows: u32) -> CharFrame {
    let grid = GridSize::new(columns, rows);
    let cells = (0..grid.cell_count())
        .map(|i| {
            if i % 5 == 0 {
                CharCell::BLANK
            } else {
                CharCell {
                    ch: 'x',
                    fg: [u8::try_from(i % 251).unwrap(), 9, 200, 255],
                    bg: [1, 2, 3, 255],
                }
            }
        })
        .collect();
    CharFrame::try_new(grid, cells).unwrap()
}

fn cfg(rate: f64, life: f64, alpha: f64, cap: u32, seed: u32) -> ParticleOverlayConfig {
    ParticleOverlayConfig::parse(true, rate, life, alpha, cap, seed).unwrap()
}

fn bind(config: ParticleOverlayConfig, t: &GlyphTable) -> ParticleOverlayLookup {
    ParticleOverlayLookup::bind(config, &['A', 'B'], t).unwrap()
}

fn hash(frame: &CharFrame) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for cell in frame.cells() {
        for b in u32::from(cell.ch)
            .to_le_bytes()
            .into_iter()
            .chain(cell.fg)
            .chain(cell.bg)
        {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

#[test]
fn defaults_disabled_identity_allocates_no_pool_or_bytes() {
    let t = table(false);
    for (c, r) in [(4, 4), (240, 68)] {
        let input = fixture(c, r);
        for config in [
            ParticleOverlayConfig::from_preset("off", 1).unwrap(),
            ParticleOverlayConfig::from_preset("reduced-motion", 1).unwrap(),
            ParticleOverlayConfig::parse(false, 500.0, 5.0, 1.0, 20_000, 1).unwrap(),
            cfg(0.0, 1.0, 1.0, 100, 1),
            cfg(100.0, 1.0, 0.0, 100, 1),
            cfg(100.0, 1.0, 1.0, 0, 1),
        ] {
            assert!(config.is_identity());
            assert_eq!(config.effective_cap(u32::MAX), 0);
            assert_eq!(config.resource_bytes(1 << 40, u32::MAX), 0);
            let lookup = bind(config, &t);
            assert!(live_particles(&lookup, c, r, 5000, u32::MAX).is_empty());
            for step in 0..600_u64 {
                let out = apply_particle_overlay(
                    &input,
                    &lookup,
                    &t,
                    step * 16,
                    u32::MAX,
                    false,
                    Budget::new(1, 1, 1),
                )
                .unwrap();
                assert_eq!(out, input);
            }
        }
    }
}

#[test]
fn descriptor_and_presets_are_off_by_default_and_not_graph_nodes() {
    let d = std::hint::black_box(PARTICLE_OVERLAY_DESCRIPTOR);
    assert!(!d.is_graph_node);
    assert_eq!(d.stage, "character-effect");
    assert!(!d.allocates_history);
    assert!(!d.allocates_offscreen_target);
    assert!(!PARTICLE_OVERLAY_PRESETS[0].enabled);
    assert_eq!(PARTICLE_OVERLAY_PRESETS[0].id, "off");
    let sparse = ParticleOverlayConfig::from_preset("sparse", 3).unwrap();
    assert_eq!(sparse.emission_milli_per_second(), 10_000);
    assert_eq!(sparse.lifetime_ms(), 2000);
    assert_eq!(sparse.alpha_q8(), 64);
    assert!(
        PARTICLE_OVERLAY_PRESETS
            .iter()
            .all(|p| !p.tooltip.is_empty())
    );
    assert!(ParticleOverlayConfig::from_preset("nope", 0).is_none());
}

#[test]
fn invalid_configs_are_rejected_before_allocation() {
    let bad = Error::Malformed(MalformedReason::InvalidConfiguration);
    let p = ParticleOverlayConfig::parse;
    for (rate, life, alpha, cap) in [
        (f64::NAN, 1.0, 0.5, 10),
        (f64::INFINITY, 1.0, 0.5, 10),
        (-0.1, 1.0, 0.5, 10),
        (1000.1, 1.0, 0.5, 10),
        (10.0, 0.049, 0.5, 10),
        (10.0, 30.1, 0.5, 10),
        (10.0, f64::NAN, 0.5, 10),
        (10.0, 1.0, -0.01, 10),
        (10.0, 1.0, 1.01, 10),
        (10.0, 1.0, f64::NAN, 10),
        (10.0, 1.0, 0.5, MAX_PARTICLES + 1),
    ] {
        assert_eq!(
            p(true, rate, life, alpha, cap, 0),
            Err(bad),
            "{rate} {life} {alpha} {cap}"
        );
    }
    // Inclusive boundaries are accepted.
    assert!(p(true, 0.0, 0.05, 0.0, 0, 0).is_ok());
    assert!(p(true, 1000.0, 30.0, 1.0, MAX_PARTICLES, 0).is_ok());
}

#[test]
fn storm_never_exceeds_effective_cap_and_every_particle_expires() {
    let t = table(false);
    let config = cfg(1000.0, 30.0, 1.0, MAX_PARTICLES, 9);
    let lookup = bind(config, &t);
    for global in [1_u32, 7, 500, 2000, MAX_PARTICLES, u32::MAX] {
        let cap = config.effective_cap(global);
        assert!(cap <= global.min(MAX_PARTICLES));
        for time in [0_u64, 1, 999, 30_000, 45_000, 600_000] {
            let live = live_particles(&lookup, 240, 68, time, global);
            assert!(
                live.len() as u32 <= cap,
                "cap {cap} global {global} t {time}"
            );
        }
    }
    // Artist cap lower than the global cap wins; global lower than the artist cap wins.
    assert_eq!(cfg(1000.0, 30.0, 1.0, 50, 1).effective_cap(u32::MAX), 50);
    assert_eq!(cfg(1000.0, 30.0, 1.0, 5000, 1).effective_cap(20), 20);
    // Steady state bounds a sparse config far below its artist cap.
    assert_eq!(cfg(10.0, 2.0, 0.25, 5000, 1).effective_cap(u32::MAX), 21);

    // Every particle expires: emission stops conceptually when none is younger than lifetime.
    let slow = cfg(1.0, 0.05, 1.0, 100, 4);
    let lookup = bind(slow, &t);
    // Particle k is born at k seconds and lives 50 ms.
    assert_eq!(live_particles(&lookup, 8, 8, 3000, 100).len(), 1);
    assert!(live_particles(&lookup, 8, 8, 3050, 100).is_empty());
    assert!(live_particles(&lookup, 8, 8, 3500, 100).is_empty());
    // Pre-birth times never produce particles.
    assert!(live_particles(&lookup, 8, 8, 0, 100).len() <= 1);
}

#[test]
fn output_is_reproducible_frame_rate_independent_and_seed_dependent() {
    let t = table(false);
    let input = fixture(240, 68);
    let lookup = bind(cfg(1000.0, 2.0, 1.0, 5000, 77), &t);
    let a = apply_particle_overlay(&input, &lookup, &t, 4200, u32::MAX, false, BIG).unwrap();
    let b = apply_particle_overlay(&input, &lookup, &t, 4200, u32::MAX, false, BIG).unwrap();
    assert_eq!(a, b);
    assert_ne!(a, input);
    let other = bind(cfg(1000.0, 2.0, 1.0, 5000, 78), &t);
    let c = apply_particle_overlay(&input, &other, &t, 4200, u32::MAX, false, BIG).unwrap();
    assert_ne!(hash(&a), hash(&c));
    // Stateless: stepping through 20/30/60 fps schedules reaches identical cells at a shared time.
    for fps in [20_u64, 30, 60] {
        let mut last = None;
        let mut step = 0;
        while step * 1000 / fps <= 4200 {
            let time = step * 1000 / fps;
            last = Some((
                time,
                apply_particle_overlay(&input, &lookup, &t, time, u32::MAX, false, BIG).unwrap(),
            ));
            step += 1;
        }
        let (time, frame) = last.unwrap();
        let direct =
            apply_particle_overlay(&input, &lookup, &t, time, u32::MAX, false, BIG).unwrap();
        assert_eq!(frame, direct);
    }
}

#[test]
fn cells_stay_valid_for_the_font_and_grid_for_600_steps() {
    let t = table(false);
    for (c, r) in [(1, 1), (4, 4), (240, 68)] {
        let input = fixture(c, r);
        for config in [
            ParticleOverlayConfig::from_preset("sparse", 5).unwrap(),
            cfg(1000.0, 30.0, 1.0, MAX_PARTICLES, 5),
            cfg(1000.0, 0.05, 1.0, 10, 5),
        ] {
            let lookup = bind(config, &t);
            for step in 0..600_u64 {
                let out = apply_particle_overlay(&input, &lookup, &t, step * 50, 4096, false, BIG)
                    .unwrap();
                assert_eq!(out.grid(), input.grid());
                assert_eq!(out.cells().len(), input.cells().len());
                for (a, b) in input.cells().iter().zip(out.cells()) {
                    // Glyphs are the input's or one of the bound set; alpha channels stay valid.
                    assert!(b.ch == a.ch || b.ch == 'A' || b.ch == 'B');
                    assert!(b.fg[3] >= a.fg[3].min(1) || a.fg[3] == 0);
                }
            }
        }
    }
}

#[test]
fn reduced_motion_is_identity_and_does_not_change_seed() {
    let t = table(false);
    let input = fixture(64, 20);
    let config = cfg(1000.0, 2.0, 1.0, 5000, 31);
    let lookup = bind(config, &t);
    let moving = apply_particle_overlay(&input, &lookup, &t, 3000, u32::MAX, false, BIG).unwrap();
    let still = apply_particle_overlay(
        &input,
        &lookup,
        &t,
        3000,
        u32::MAX,
        true,
        Budget::new(1, 1, 1),
    )
    .unwrap();
    let resumed = apply_particle_overlay(&input, &lookup, &t, 3000, u32::MAX, false, BIG).unwrap();
    assert_eq!(still, input);
    assert_ne!(moving, input);
    assert_eq!(moving, resumed);
    assert_eq!(lookup.config().seed(), 31);
}

#[test]
fn budget_is_checked_before_allocation_and_global_cap_zero_is_identity() {
    let t = table(false);
    let input = fixture(240, 68);
    let config = cfg(1000.0, 30.0, 1.0, 5000, 2);
    let lookup = bind(config, &t);
    let need = config.resource_bytes(input.grid().cell_count(), 5000);
    assert!(need > input.grid().cell_count() * 12);
    assert_eq!(
        apply_particle_overlay(
            &input,
            &lookup,
            &t,
            9000,
            5000,
            false,
            Budget::new(need - 1, 1, 1)
        ),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    assert!(
        apply_particle_overlay(
            &input,
            &lookup,
            &t,
            9000,
            5000,
            false,
            Budget::new(need, 1, 1)
        )
        .is_ok()
    );
    assert_eq!(
        apply_particle_overlay(&input, &lookup, &t, 9000, 0, false, Budget::new(1, 1, 1)).unwrap(),
        input
    );
    // Maximum supported configuration stays within the declared per-particle accounting.
    let max = cfg(1000.0, 30.0, 1.0, MAX_PARTICLES, 2);
    assert_eq!(
        max.resource_bytes(0, u32::MAX),
        u64::from(max.effective_cap(u32::MAX)) * 32
    );
}

#[test]
fn font_changes_and_bad_glyph_sets_are_rejected() {
    let t = table(false);
    let narrow = table(true);
    let config = cfg(100.0, 2.0, 1.0, 100, 1);
    let lookup = bind(config, &t);
    let input = fixture(8, 8);
    assert_eq!(
        apply_particle_overlay(&input, &lookup, &narrow, 1000, 100, false, BIG),
        Err(Error::Malformed(MalformedReason::GlyphTableMismatch))
    );
    // Rebinding after a font change remaps against the new table.
    assert!(ParticleOverlayLookup::bind(config, &['A'], &narrow).is_ok());
    assert_eq!(
        ParticleOverlayLookup::bind(config, &['Z'], &t),
        Err(Error::Malformed(MalformedReason::GlyphIndexOutOfRange))
    );
    for set in [&[][..], &[' '][..], &['\n'][..], &['A'; 17][..]] {
        assert_eq!(
            ParticleOverlayLookup::bind(config, set, &t),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration))
        );
    }
}

#[test]
fn grid_changes_between_frames_never_write_out_of_bounds() {
    let t = table(false);
    let lookup = bind(cfg(1000.0, 30.0, 1.0, 5000, 8), &t);
    for (c, r) in [(1, 1), (1, 68), (240, 1), (4, 4), (240, 68), (4, 4)] {
        let input = fixture(c, r);
        let out = apply_particle_overlay(&input, &lookup, &t, 20_000, 5000, false, BIG).unwrap();
        assert_eq!(out.cells().len() as u64, input.grid().cell_count());
    }
}
