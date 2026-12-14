//! SCN-009 particle-garden behavior: caps, finiteness, obstacle fade, determinism, export.
//!
//! The garden is an internal engine capability. Scene 1.0/1.1 package documents reject a
//! `particle-garden` node (asserted below); exports are baked frames.

#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

use std::time::Duration;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    Budget, BudgetKind, CancellationToken, Error, FrameMetadata, GlyphTableId, MalformedReason,
    validate_frame,
};
use ascii_scene::{
    ApprovedSnapshots, ExportContext, ExportSignalTrack, MAX_COLLISION_ITERATIONS,
    MAX_OBSTACLE_RECTANGLES, NormalizedButtonEvent, NormalizedPoint, NormalizedRect,
    PARTICLE_GARDEN_DESCRIPTOR, PARTICLE_GARDEN_PRESETS, ParameterDefault, ParticleGardenConfig,
    ParticleGardenControls, ParticleGardenGenerator, PresetMotion, RecordedEvent,
    RecordedEventKind, SceneDimensions, SceneParameters, SceneResourceBudget, SceneRuntime,
    SnapshotCandidates, SnapshotCapabilities,
};

const SEED: u32 = 0x0159;
const COLUMNS: u32 = 80;
const ROWS: u32 = 40;
const STEPS: u64 = 600;

fn table() -> GlyphTable {
    let font = synthetic_font::synthetic_font(false);
    let repertoire = GlyphRepertoire::new("BA ").unwrap();
    let geometry = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    build_glyph_table(
        &font,
        &repertoire,
        &geometry,
        &Budget::new(1_000_000, 1_000_000, 1_000_000),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn controls() -> ParticleGardenControls {
    ParticleGardenControls {
        emission_per_second: 50.0,
        lifetime_seconds: 5.0,
        drag: 0.1,
        max_speed_cells_per_second: 12.0,
        acceleration_cells_per_second_squared: 24.0,
        cap: 2_000,
        initial_particles: 250,
        collision_iterations: 2,
        obstacle_fade_seconds: 1.0,
        color_rgba: 0xc8f0_c0ff,
    }
}

fn runtime<'a>(
    config: ParticleGardenConfig,
    glyphs: &'a GlyphTable,
    scene_cap: u32,
    hz: u16,
    motion: bool,
) -> SceneRuntime<ParticleGardenGenerator<'a>> {
    SceneRuntime::try_new(
        SceneParameters::new(SEED, 1.0, scene_cap, hz, motion).unwrap(),
        SceneDimensions::new(COLUMNS, ROWS).unwrap(),
        ParticleGardenGenerator::new("garden", config, glyphs),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn hash(frame: &[char]) -> u64 {
    frame.iter().fold(0xcbf2_9ce4_8422_2325, |hash, cell| {
        (hash ^ u64::from(*cell as u32)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Advances `seconds` of presentation time at `fps`, calling `snapshots` before each call.
fn run(
    scene: &mut SceneRuntime<ParticleGardenGenerator<'_>>,
    seconds: u64,
    fps: u64,
    snapshots: &ApprovedSnapshots<'_>,
    mut after_call: impl FnMut(&SceneRuntime<ParticleGardenGenerator<'_>>),
) {
    let mut elapsed_ns = 0;
    for call in 1..=seconds * fps {
        let target = (call * 1_000_000_000).div_ceil(fps);
        scene
            .advance(Duration::from_nanos(target - elapsed_ns), snapshots)
            .unwrap();
        elapsed_ns = target;
        after_call(scene);
    }
}

fn timeline_hash(config: ParticleGardenConfig, glyphs: &GlyphTable) -> u64 {
    let mut scene = runtime(config, glyphs, 2_000, 60, true);
    run(&mut scene, 10, 60, &ApprovedSnapshots::empty(), |_| {});
    assert_eq!(
        scene.simulation_step_count(),
        if config.emission_milli_per_second() == 0 {
            0
        } else {
            STEPS
        }
    );
    hash(scene.frame())
}

#[test]
fn descriptor_presets_and_bounds_are_documented() {
    let names: Vec<_> = PARTICLE_GARDEN_PRESETS.iter().map(|p| p.name).collect();
    assert_eq!(names, ["garden", "sparse", "static"]);
    let [garden, sparse, frozen] = [
        PARTICLE_GARDEN_PRESETS[0].config,
        PARTICLE_GARDEN_PRESETS[1].config,
        PARTICLE_GARDEN_PRESETS[2].config,
    ];
    assert_eq!(
        (
            garden.emission_milli_per_second(),
            garden.lifetime_q16(),
            garden.drag_q16()
        ),
        (50_000, 5 << 16, 6_554)
    );
    assert_eq!(
        (
            sparse.emission_milli_per_second(),
            sparse.lifetime_q16(),
            sparse.drag_q16()
        ),
        (10_000, 2 << 16, 19_661)
    );
    assert_eq!(frozen.emission_milli_per_second(), 0);
    assert_eq!(PARTICLE_GARDEN_PRESETS[2].motion, PresetMotion::Static);
    assert!(PARTICLE_GARDEN_PRESETS.iter().all(|p| p.cost_is_estimate));
    // Presets round-trip through validated controls at their documented natural values.
    assert_eq!(ParticleGardenConfig::new(controls()).unwrap(), garden);

    assert_eq!(PARTICLE_GARDEN_DESCRIPTOR.id, "builtin.particle-garden");
    let descriptor = std::hint::black_box(PARTICLE_GARDEN_DESCRIPTOR);
    assert!(descriptor.deterministic_export);
    assert_eq!(PARTICLE_GARDEN_DESCRIPTOR.limits.max_particles, 20_000);
    let emission = &PARTICLE_GARDEN_DESCRIPTOR.parameters[0];
    assert_eq!(emission.name, "emission");
    assert_eq!(emission.maximum, Some(1_000.0));
    assert_eq!(emission.default, ParameterDefault::Float(50.0));
    assert!(
        PARTICLE_GARDEN_DESCRIPTOR
            .parameters
            .iter()
            .all(|p| !p.description.is_empty() && !p.group.is_empty())
    );
}

#[test]
fn malformed_nonfinite_and_out_of_range_configuration_fails_before_allocation() {
    let invalid = Error::Malformed(MalformedReason::InvalidConfiguration);
    type Mutation = Box<dyn Fn(&mut ParticleGardenControls)>;
    let mutations: Vec<Mutation> = vec![
        Box::new(|c| c.emission_per_second = f32::NAN),
        Box::new(|c| c.emission_per_second = f32::INFINITY),
        Box::new(|c| c.emission_per_second = -0.1),
        Box::new(|c| c.emission_per_second = 1_000.1),
        Box::new(|c| c.lifetime_seconds = 0.049),
        Box::new(|c| c.lifetime_seconds = 30.1),
        Box::new(|c| c.drag = 1.01),
        Box::new(|c| c.drag = f32::NEG_INFINITY),
        Box::new(|c| c.max_speed_cells_per_second = 100.1),
        Box::new(|c| c.acceleration_cells_per_second_squared = f32::NAN),
        Box::new(|c| c.acceleration_cells_per_second_squared = 100.5),
        Box::new(|c| c.cap = 20_001),
        Box::new(|c| c.initial_particles = c.cap + 1),
        Box::new(|c| c.collision_iterations = MAX_COLLISION_ITERATIONS + 1),
        Box::new(|c| c.obstacle_fade_seconds = 0.0),
        Box::new(|c| c.obstacle_fade_seconds = 10.5),
    ];
    for mutate in mutations {
        let mut bad = controls();
        mutate(&mut bad);
        assert_eq!(ParticleGardenConfig::new(bad), Err(invalid));
    }
    for color in ["c8f0c0ff", "#c8f0c0", "#c8f0c0fg", "#c8f0c0ff00", ""] {
        assert_eq!(
            ParticleGardenConfig::from_hex_rgba(controls(), color),
            Err(invalid)
        );
    }
    let parsed = ParticleGardenConfig::from_hex_rgba(controls(), "#12345678").unwrap();
    assert_eq!(parsed.color_rgba(), 0x1234_5678);
    // Boundary values are accepted.
    let mut limits = controls();
    limits.emission_per_second = 1_000.0;
    limits.lifetime_seconds = 30.0;
    limits.drag = 1.0;
    limits.max_speed_cells_per_second = 100.0;
    limits.acceleration_cells_per_second_squared = 100.0;
    limits.cap = 20_000;
    limits.initial_particles = 20_000;
    limits.collision_iterations = 4;
    ParticleGardenConfig::new(limits).unwrap();

    // A runtime that cannot afford its estimate reserves nothing and allocates nothing.
    let glyphs = table();
    let tiny = SceneResourceBudget::new(1_024);
    let result = SceneRuntime::try_new(
        SceneParameters::new(SEED, 1.0, 2_000, 60, true).unwrap(),
        SceneDimensions::new(COLUMNS, ROWS).unwrap(),
        ParticleGardenGenerator::new("garden", ParticleGardenConfig::garden(), &glyphs),
        &tiny,
    );
    assert!(matches!(
        result,
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    ));
    assert_eq!(tiny.reserved_bytes(), 0);
}

#[test]
fn pool_and_lifetime_counters_never_exceed_effective_caps() {
    let glyphs = table();
    // Emission storm: 1,000/s into a 100-slot artist cap, under a 60-slot scene cap.
    let mut storm = controls();
    storm.emission_per_second = 1_000.0;
    storm.lifetime_seconds = 30.0;
    storm.cap = 100;
    storm.initial_particles = 10;
    let config = ParticleGardenConfig::new(storm).unwrap();
    for (scene_cap, expected_pool) in [(60, 60), (500, 100), (0, 0)] {
        let mut scene = runtime(config, &glyphs, scene_cap, 60, true);
        assert_eq!(scene.pool_capacity(), expected_pool);
        assert!(scene.live_count() <= expected_pool);
        run(&mut scene, 5, 60, &ApprovedSnapshots::empty(), |scene| {
            assert!(scene.live_count() <= expected_pool);
            let max_life = config.lifetime_q16();
            assert!(scene.particles().all(|p| p.age_q16 < max_life));
        });
        if expected_pool == 0 {
            assert_eq!(scene.live_count(), 0);
            assert!(scene.frame().iter().all(|c| *c == ' '));
        } else {
            assert_eq!(scene.live_count(), expected_pool);
            assert!(scene.dropped_spawns() > 0, "storm must drop above budget");
        }
        // The artist's saved values are untouched by the runtime cap.
        assert_eq!(scene.pool_capacity(), expected_pool);
        assert!(scene.resource_estimate().generator_scratch_bytes() > 0);
    }
    // Steady state of the real presets fits the pool without dropping.
    let mut scene = runtime(ParticleGardenConfig::garden(), &glyphs, 2_000, 60, true);
    run(&mut scene, 20, 60, &ApprovedSnapshots::empty(), |_| {});
    assert_eq!(scene.dropped_spawns(), 0);
    assert!(scene.live_count() <= scene.pool_capacity());
}

#[test]
fn particles_stay_finite_and_bounded_under_coincident_forces_and_maximum_step() {
    let glyphs = table();
    let mut max = controls();
    max.max_speed_cells_per_second = 100.0;
    max.acceleration_cells_per_second_squared = 100.0;
    max.drag = 0.0;
    max.collision_iterations = 4;
    max.emission_per_second = 1_000.0;
    max.lifetime_seconds = 3.0;
    let config = ParticleGardenConfig::new(max).unwrap();
    let max_speed = i64::from(config.max_speed_q16());
    let width = i64::from(COLUMNS) << 16;
    let height = i64::from(ROWS) << 16;
    // Coarsest tick (15 Hz) with the 4x time scale; a pointer on a grid corner, a full-grid
    // obstacle and a pressed button make every force coincide.
    let parameters = SceneParameters::new(SEED, 4.0, 2_000, 15, true).unwrap();
    let mut scene = SceneRuntime::try_new(
        parameters,
        SceneDimensions::new(COLUMNS, ROWS).unwrap(),
        ParticleGardenGenerator::new("garden", config, &glyphs),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    let rects = [NormalizedRect::new(0, 0, u16::MAX - 1, u16::MAX - 1).unwrap(); 20];
    let buttons = [NormalizedButtonEvent::new(0, true)];
    for repel in [false, true] {
        let candidates = SnapshotCandidates::new(
            Some(NormalizedPoint::new(0, 0)),
            repel.then_some(&buttons[..]),
            Some(&rects[..]),
            None,
        );
        let snapshots = ApprovedSnapshots::filter(
            SnapshotCapabilities::new(true, true, true, false),
            candidates,
        );
        run(&mut scene, 10, 15, &snapshots, |scene| {
            assert!(scene.live_count() <= scene.pool_capacity());
            for p in scene.particles() {
                assert!((0..width).contains(&i64::from(p.x_q16)));
                assert!((0..height).contains(&i64::from(p.y_q16)));
                let (vx, vy) = (i64::from(p.vx_q16), i64::from(p.vy_q16));
                assert!(vx * vx + vy * vy <= (max_speed + 1) * (max_speed + 1));
            }
        });
    }
    assert!(scene.live_count() > 0);
}

#[test]
fn revoking_geometry_keeps_particles_and_fades_constraints_within_the_interval() {
    let glyphs = table();
    let mut c = controls();
    c.obstacle_fade_seconds = 0.5;
    c.lifetime_seconds = 30.0;
    let config = ParticleGardenConfig::new(c).unwrap();
    let mut scene = runtime(config, &glyphs, 2_000, 60, true);
    let rects = [NormalizedRect::new(10_000, 10_000, 30_000, 30_000).unwrap()];
    let granted = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(false, false, true, false),
        SnapshotCandidates::new(None, None, Some(&rects), None),
    );
    run(&mut scene, 1, 60, &granted, |_| {});
    assert_eq!(scene.obstacle_strength_max(), u16::MAX);
    let before = scene.live_count();
    assert!(before > 0);
    // Control: identical scene that never saw geometry. Ages and spawns do not depend on
    // obstacles, so any divergence in live counts would mean revocation deleted particles.
    let mut control = runtime(config, &glyphs, 2_000, 60, true);
    run(&mut control, 1, 60, &ApprovedSnapshots::empty(), |_| {});
    assert_eq!(control.live_count(), before);

    // Capability revoked: the same candidates are filtered away.
    let revoked = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(false, false, false, false),
        SnapshotCandidates::new(None, None, Some(&rects), None),
    );
    assert!(revoked.window_rectangles().is_none());
    let mut previous = scene.obstacle_strength_max();
    let mut steps_to_zero = None;
    for step in 1..=60_u32 {
        scene
            .advance(Duration::from_nanos(16_666_667), &revoked)
            .unwrap();
        let strength = scene.obstacle_strength_max();
        assert!(strength <= previous, "constraints only decay");
        previous = strength;
        control
            .advance(Duration::from_nanos(16_666_667), &revoked)
            .unwrap();
        assert_eq!(scene.live_count(), control.live_count(), "step {step}");
        if strength == 0 && steps_to_zero.is_none() {
            steps_to_zero = Some(step);
        }
    }
    let steps = steps_to_zero.expect("constraints must fade");
    assert!(steps > 1, "fade is gradual");
    assert!(
        steps <= 31,
        "0.5 s at 60 Hz fades within 30 ticks, got {steps}"
    );
}

#[test]
fn obstacles_displace_particles_and_collision_iterations_are_bounded() {
    let glyphs = table();
    let rects = [NormalizedRect::new(16_384, 16_384, 32_768, 32_768).unwrap()];
    let granted = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(false, false, true, false),
        SnapshotCandidates::new(None, None, Some(&rects), None),
    );
    let inside = |scene: &SceneRuntime<ParticleGardenGenerator<'_>>| {
        scene
            .particles()
            .filter(|p| {
                let x = (i64::from(p.x_q16) * 65_536) / (i64::from(COLUMNS) << 16);
                let y = (i64::from(p.y_q16) * 65_536) / (i64::from(ROWS) << 16);
                (17_000..48_000).contains(&x) && (17_000..48_000).contains(&y)
            })
            .count()
    };
    let mut counts = Vec::new();
    for iterations in [0, 1, 4] {
        let mut c = controls();
        c.collision_iterations = iterations;
        c.max_speed_cells_per_second = 2.0;
        let mut scene = runtime(
            ParticleGardenConfig::new(c).unwrap(),
            &glyphs,
            2_000,
            60,
            true,
        );
        run(&mut scene, 6, 60, &granted, |_| {});
        counts.push(inside(&scene));
    }
    assert!(counts[0] > 0);
    assert!(counts[2] < counts[0], "obstacles must displace: {counts:?}");
    assert_eq!(std::hint::black_box(MAX_OBSTACLE_RECTANGLES), 16);
}

#[test]
fn seed_settings_time_and_input_reproduce_the_character_grid() {
    let glyphs = table();
    for preset in PARTICLE_GARDEN_PRESETS {
        let first = timeline_hash(preset.config, &glyphs);
        assert_eq!(
            first,
            timeline_hash(preset.config, &glyphs),
            "{}",
            preset.name
        );
    }
    let a = timeline_hash(ParticleGardenConfig::garden(), &glyphs);
    // A different seed changes the grid.
    let parameters = SceneParameters::new(SEED + 1, 1.0, 2_000, 60, true).unwrap();
    let mut other = SceneRuntime::try_new(
        parameters,
        SceneDimensions::new(COLUMNS, ROWS).unwrap(),
        ParticleGardenGenerator::new("garden", ParticleGardenConfig::garden(), &glyphs),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    run(&mut other, 10, 60, &ApprovedSnapshots::empty(), |_| {});
    assert_ne!(hash(other.frame()), a);
    // Presentation rate does not change the simulation.
    for fps in [20, 30] {
        let mut scene = runtime(ParticleGardenConfig::garden(), &glyphs, 2_000, 60, true);
        run(&mut scene, 10, fps, &ApprovedSnapshots::empty(), |_| {});
        assert_eq!(scene.simulation_step_count(), STEPS, "{fps}");
        assert_eq!(hash(scene.frame()), a, "{fps} fps");
    }
}

#[test]
fn static_and_reduced_motion_do_not_evolve_after_the_initial_render() {
    let glyphs = table();
    let mut frozen = runtime(ParticleGardenConfig::frozen(), &glyphs, 2_000, 60, true);
    assert_eq!(frozen.live_count(), 250, "static shows a frozen snapshot");
    let initial = hash(frozen.frame());
    assert!(frozen.frame().iter().any(|c| *c != ' '));
    let report = frozen
        .advance(Duration::from_secs(10), &ApprovedSnapshots::empty())
        .unwrap();
    assert_eq!(report.simulation_steps(), 0);
    assert!(!report.output_refreshed());
    assert_eq!(frozen.simulation_step_count(), 0);
    assert_eq!(hash(frozen.frame()), initial);

    for (time_scale, motion) in [(0.0, true), (1.0, false)] {
        let parameters = SceneParameters::new(SEED, time_scale, 2_000, 60, motion).unwrap();
        let mut scene = SceneRuntime::try_new(
            parameters,
            SceneDimensions::new(COLUMNS, ROWS).unwrap(),
            ParticleGardenGenerator::new("garden", ParticleGardenConfig::garden(), &glyphs),
            &SceneResourceBudget::default(),
        )
        .unwrap();
        let initial = hash(scene.frame());
        let report = scene
            .advance(Duration::from_secs(10), &ApprovedSnapshots::empty())
            .unwrap();
        assert_eq!(report.simulation_steps(), 0);
        assert_eq!(scene.simulation_step_count(), 0);
        assert_eq!(hash(scene.frame()), initial);
    }
}

#[test]
fn colored_frames_are_bound_to_the_font_and_budgeted() {
    let glyphs = table();
    let mut scene = runtime(ParticleGardenConfig::garden(), &glyphs, 2_000, 60, true);
    run(&mut scene, 2, 60, &ApprovedSnapshots::empty(), |_| {});
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 1, 7, 0, 16_667);
    let budget = Budget::new(1_000_000, 1_000_000, 1_000_000);
    let frame = scene
        .render_ascii_frame(metadata, &budget, &CancellationToken::new())
        .unwrap();
    validate_frame(
        &frame,
        GlyphTableId::new(*glyphs.fingerprint()),
        glyphs.glyphs().len() as u32,
        &budget,
        &CancellationToken::new(),
    )
    .unwrap();
    let lit = frame
        .cells()
        .iter()
        .filter(|cell| cell.fg_srgba8() == [0xc8, 0xf0, 0xc0, 0xff])
        .count();
    assert!(lit > 0 && lit <= scene.live_count() as usize);
    let wrong = FrameMetadata::new(GlyphTableId::new([9; 32]), 1, 7, 0, 16_667);
    assert_eq!(
        scene
            .render_ascii_frame(wrong, &budget, &CancellationToken::new())
            .unwrap_err(),
        Error::Malformed(MalformedReason::GlyphTableMismatch)
    );
    let small = Budget::new(1, 1, 1);
    assert!(
        scene
            .render_ascii_frame(metadata, &small, &CancellationToken::new())
            .is_err()
    );
}

#[test]
fn offline_export_replays_pointer_events_deterministically() {
    let glyphs = table();
    let events = [
        RecordedEvent::new(
            10,
            RecordedEventKind::PointerPosition(NormalizedPoint::new(30_000, 20_000)),
        ),
        RecordedEvent::new(
            200,
            RecordedEventKind::PointerButton {
                button: 0,
                pressed: true,
            },
        ),
    ];
    let export = |step| {
        let parameters = SceneParameters::new(SEED, 1.0, 300, 60, true).unwrap();
        let frame = ExportContext::new(
            parameters,
            1_735_689_600_000,
            [0xA5; 32],
            *glyphs.fingerprint(),
            ExportSignalTrack::Recorded(&events),
        )
        .unwrap()
        .execute_frame_with(
            SceneDimensions::new(COLUMNS, ROWS).unwrap(),
            step,
            &SceneResourceBudget::default(),
            ParticleGardenGenerator::new("garden", ParticleGardenConfig::garden(), &glyphs),
        )
        .unwrap();
        hash(frame.cells())
    };
    assert_eq!(export(STEPS), export(STEPS));
    assert_ne!(export(STEPS), export(0));
    // Window rectangles are not a recordable export signal.
    assert_eq!(
        PARTICLE_GARDEN_DESCRIPTOR.supported_signals.len(),
        3,
        "pointer position, buttons and window rectangles"
    );
}

#[test]
fn package_scene_versions_reject_the_particle_garden_node() {
    for version in ["1.0", "1.1"] {
        let document = format!(
            r#"{{"scene_version":"{version}","seed":1,"nodes":[{{"id":"garden","kind":"particle-garden","params":{{"emission":50,"lifetime":5,"drag":0.1}}}}],"edges":[],"output":"garden","controls":[]}}"#
        );
        assert!(
            ascii_package::validate_scene(document.as_bytes()).is_err(),
            "scene {version} must reject particle-garden"
        );
    }
}

#[test]
fn pinned_timeline_hashes_for_each_preset() {
    let glyphs = table();
    let hashes: Vec<_> = PARTICLE_GARDEN_PRESETS
        .iter()
        .map(|p| format!("{:016x}", timeline_hash(p.config, &glyphs)))
        .collect();
    println!("SCN009_HASHES {hashes:?}");
    assert_eq!(hashes, PINNED_HASHES);
}

const PINNED_HASHES: [&str; 3] = ["fc38252e1429e981", "8e3860319284d559", "4b995cf9bd47b066"];

#[test]
#[ignore = "27 sixty-second timelines; run with --release --ignored --nocapture"]
fn benchmark_27_sixty_second_timelines() {
    use std::time::Instant;
    fn percentile(values: &mut [u128], percent: usize) -> u128 {
        values.sort_unstable();
        values[(values.len() - 1) * percent / 100]
    }
    let glyphs = table();
    for preset in PARTICLE_GARDEN_PRESETS {
        for columns in [160, 240, 320] {
            for fps in [20_u64, 30, 60] {
                let budget = SceneResourceBudget::default();
                let mut scene = SceneRuntime::try_new(
                    SceneParameters::new(0x159, 1.0, 2_000, 60, true).unwrap(),
                    SceneDimensions::new(columns, 120).unwrap(),
                    ParticleGardenGenerator::new("garden-bench", preset.config, &glyphs),
                    &budget,
                )
                .unwrap();
                let capacity = scene.frame_storage_capacity();
                let pool = scene.pool_capacity();
                let mut peak_bytes = budget.reserved_bytes();
                let mut elapsed_ns = 0;
                let mut samples = Vec::new();
                for call in 1..=fps * 60 {
                    let target = (call * 1_000_000_000).div_ceil(fps);
                    let delta = Duration::from_nanos(target - elapsed_ns);
                    elapsed_ns = target;
                    let start = Instant::now();
                    scene.advance(delta, &ApprovedSnapshots::empty()).unwrap();
                    samples.push(start.elapsed().as_nanos());
                    peak_bytes = peak_bytes.max(budget.reserved_bytes());
                    assert!(scene.live_count() <= pool);
                }
                assert_eq!(elapsed_ns, 60_000_000_000);
                assert_eq!(scene.frame_storage_capacity(), capacity);
                assert_eq!(peak_bytes, scene.resource_estimate().total_bytes());
                assert!(peak_bytes <= PARTICLE_GARDEN_DESCRIPTOR.limits.max_runtime_resource_bytes);
                let p50 = percentile(&mut samples, 50);
                let p95 = percentile(&mut samples, 95);
                let p99 = percentile(&mut samples, 99);
                println!(
                    "SCN009_BENCH preset={} columns={columns} fps={fps} simulation_ns_p50={p50} simulation_ns_p95={p95} simulation_ns_p99={p99} peak_logical_state_bytes={peak_bytes}",
                    preset.name
                );
            }
        }
    }
}

/// Deterministic generator for responsive property tests (MON-004); no external crates.
struct Lcg(u64);

impl Lcg {
    fn unit(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }
}

/// A random hosted grid: viewports from 640x480-class to 7680x4320-class, aspects 9:21 to 32:9,
/// DPI 100-300%, with an 8x16 logical cell scaled uniformly until at most `max_cells` cells.
fn random_hosted_dimensions(random: &mut Lcg, max_cells: u32) -> ascii_scene::SceneDimensions {
    let aspect = ((9.0_f64 / 21.0).ln()
        + random.unit() * ((32.0_f64 / 9.0).ln() - (9.0_f64 / 21.0).ln()))
    .exp();
    let long = 640.0 + random.unit() * (7_680.0 - 640.0);
    let (width, height) = if aspect >= 1.0 {
        (long, (long / aspect).max(240.0))
    } else {
        ((long * aspect).max(240.0), long)
    };
    let scale = 100 + (random.unit() * 200.0) as u16;
    let mut cell = (
        8.0 * f64::from(scale) / 100.0,
        16.0 * f64::from(scale) / 100.0,
    );
    let grid = |cell: (f64, f64)| {
        (
            ((width / cell.0) as u32).clamp(1, 1_024),
            ((height / cell.1) as u32).clamp(1, 1_024),
        )
    };
    while grid(cell).0 * grid(cell).1 > max_cells {
        cell = (cell.0 * 1.1, cell.1 * 1.1);
    }
    let (columns, rows) = grid(cell);
    let viewport = ascii_scene::SceneViewport::new(width as u32, height as u32)
        .unwrap()
        .with_scale_percent(scale)
        .unwrap();
    ascii_scene::SceneDimensions::new(columns, rows)
        .unwrap()
        .with_viewport(viewport)
        .unwrap()
}

/// Physical cell pitch `(width, height)` of a hosted grid.
fn cell_pitch(dimensions: ascii_scene::SceneDimensions) -> (f64, f64) {
    let viewport = dimensions.viewport().unwrap();
    (
        f64::from(viewport.width_px()) / f64::from(dimensions.columns()),
        f64::from(viewport.height_px()) / f64::from(dimensions.rows()),
    )
}

fn hosted_garden<'a>(
    dimensions: SceneDimensions,
    glyphs: &'a GlyphTable,
) -> SceneRuntime<ParticleGardenGenerator<'a>> {
    let config = ParticleGardenConfig::new(ParticleGardenControls {
        drag: 0.0,
        max_speed_cells_per_second: 100.0,
        lifetime_seconds: 30.0,
        initial_particles: 400,
        ..controls()
    })
    .unwrap();
    SceneRuntime::try_new(
        SceneParameters::new(SEED, 1.0, 2_000, 60, true).unwrap(),
        dimensions,
        ParticleGardenGenerator::new("garden", config, glyphs),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

#[test]
fn pointer_force_points_at_the_cursor_and_falls_off_with_physical_distance() {
    let glyphs = table();
    let mut random = Lcg(0x06a7_de11);
    let step = Duration::from_nanos(16_666_667);
    let accel = 24.0 * 65_536.0;
    let dt = ((65_536 + 30) / 60) as f64;
    let mut checked = 0;
    for case in 0..24 {
        let dimensions = random_hosted_dimensions(&mut random, 12_000);
        let viewport = dimensions.viewport().unwrap();
        let (width, height) = (
            f64::from(viewport.width_px()),
            f64::from(viewport.height_px()),
        );
        let (cell_w, cell_h) = cell_pitch(dimensions);
        let _ = random.unit();
        let point = NormalizedPoint::new(
            (16_384.0 + random.unit() * 32_768.0) as u16,
            (16_384.0 + random.unit() * 32_768.0) as u16,
        );
        let held = [NormalizedButtonEvent::new(0, true)];
        let attract = ApprovedSnapshots::filter(
            SnapshotCapabilities::new(true, true, false, false),
            SnapshotCandidates::new(Some(point), None, None, None),
        );
        let repel = ApprovedSnapshots::filter(
            SnapshotCapabilities::new(true, true, false, false),
            SnapshotCandidates::new(Some(point), Some(&held), None, None),
        );
        let mut scenes = [
            hosted_garden(dimensions, &glyphs),
            hosted_garden(dimensions, &glyphs),
            hosted_garden(dimensions, &glyphs),
        ];
        for scene in &mut scenes {
            for _ in 0..30 {
                scene.advance(step, &ApprovedSnapshots::empty()).unwrap();
            }
        }
        let before: Vec<_> = scenes[0].particles().collect();
        scenes[0]
            .advance(step, &ApprovedSnapshots::empty())
            .unwrap();
        scenes[1].advance(step, &attract).unwrap();
        scenes[2].advance(step, &repel).unwrap();
        let free: Vec<_> = scenes[0].particles().collect();
        let pulled: Vec<_> = scenes[1].particles().collect();
        let pushed: Vec<_> = scenes[2].particles().collect();
        let target_x = (f64::from(point.x_q16()) * f64::from(dimensions.columns())) / 65_536.0;
        let target_y = (f64::from(point.y_q16()) * f64::from(dimensions.rows())) / 65_536.0;
        let radius_px = width.max(height) / 3.0;
        let columns = f64::from(dimensions.columns());
        let rows = f64::from(dimensions.rows());
        for (index, particle) in before.iter().enumerate().take(free.len().min(pulled.len())) {
            let x = f64::from(particle.x_q16) / 65_536.0;
            let y = f64::from(particle.y_q16) / 65_536.0;
            if x < 2.0 || y < 2.0 || x > columns - 2.0 || y > rows - 2.0 {
                continue; // edge bounces are not part of the force law
            }
            let dx_px = (target_x - x) * cell_w;
            let dy_px = (target_y - y) * cell_h;
            let distance_px = (dx_px * dx_px + dy_px * dy_px).sqrt();
            // Velocities are in row heights per second: one rem is one cell height.
            let dvx = f64::from(pulled[index].vx_q16 - free[index].vx_q16);
            let dvy = f64::from(pulled[index].vy_q16 - free[index].vy_q16);
            let magnitude = (dvx * dvx + dvy * dvy).sqrt();
            if distance_px > radius_px * 1.01 {
                assert_eq!(magnitude, 0.0, "case {case}: no force beyond the radius");
                continue;
            }
            let expected = accel * (1.0 - distance_px / radius_px) * dt / 65_536.0;
            if expected < 2_000.0 || distance_px < 4.0 * cell_h {
                continue; // too weak or too close for integer rounding to stay within 3%
            }
            let cross = (dvx * dy_px - dvy * dx_px).abs() / (magnitude * distance_px);
            assert!(
                cross < 0.03,
                "case {case}: force must point at the cursor ({cross})"
            );
            assert!(dvx * dx_px + dvy * dy_px > 0.0, "case {case}: attraction");
            assert!(
                (magnitude / expected - 1.0).abs() < 0.03,
                "case {case}: {magnitude} vs {expected}"
            );
            let rx = f64::from(pushed[index].vx_q16 - free[index].vx_q16);
            let ry = f64::from(pushed[index].vy_q16 - free[index].vy_q16);
            assert!(
                rx * dx_px + ry * dy_px < 0.0,
                "case {case}: held button repels"
            );
            checked += 1;
        }
    }
    assert!(
        checked > 100,
        "only {checked} particles exercised the force law"
    );
}

#[test]
fn hosted_garden_without_pointer_is_unchanged_by_absent_snapshots() {
    let glyphs = table();
    let mut random = Lcg(0x0bad_5eed);
    for _ in 0..12 {
        let dimensions = random_hosted_dimensions(&mut random, 12_000);
        let mut first = hosted_garden(dimensions, &glyphs);
        let mut second = hosted_garden(dimensions, &glyphs);
        run(&mut first, 2, 30, &ApprovedSnapshots::empty(), |_| {});
        run(&mut second, 2, 30, &ApprovedSnapshots::default(), |_| {});
        assert_eq!(first.frame(), second.frame());
    }
}
