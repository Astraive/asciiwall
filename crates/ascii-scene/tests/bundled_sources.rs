//! Bundled source adapters (FX-001): every generator node and both raster nodes execute through
//! [`BundledSources`], the graph's only [`ascii_scene::FrameSourceProvider`] in production.

#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

use std::time::Instant;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{Budget, CancellationToken, Error, GridSize, MalformedReason, UnsupportedReason};
use ascii_package::{
    CompositeMode, CompositeParams, CubeWireframeParams, EventHorizonParams, EventHorizonQuality,
    EventHorizonSpin, EventHorizonV2Params, MatrixRainParams, NoiseFieldParams, PathParams,
    PointerForceMode, PointerForceParams, Scene, SceneEdge, SceneNode, StarfieldParams,
    WavesParams,
};
use ascii_scene::{
    ApprovedRaster, ApprovedRasterAssets, BundledSources, CacheContext, CharFrame,
    ExecutionContext, MAX_SOURCE_CATCH_UP_STEPS, NormalizedPoint, PointerFeedSample, RasterAssets,
    RasterKind, RasterRequest, ReactionFeeds, SceneExecutor, SceneProgram, SceneResourceBudget,
    SceneViewport, compile_scene,
};

const BUDGET: Budget = Budget::new(1 << 26, 1 << 26, 1 << 26);
const COLUMNS: u32 = 32;
const ROWS: u32 = 18;

fn table() -> GlyphTable {
    build_glyph_table(
        &synthetic_font::synthetic_font(false),
        &GlyphRepertoire::new("BA ").unwrap(),
        &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
        &Budget::new(1_000_000, 2_000_000, 2_000_000),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn generator_nodes() -> Vec<SceneNode> {
    vec![
        SceneNode::MatrixRain {
            id: "rain".into(),
            params: MatrixRainParams {
                density: 1.0,
                speed: 10.0,
                trail_cells: 12,
                color: "#00ff66ff".into(),
            },
        },
        SceneNode::Starfield {
            id: "stars".into(),
            params: StarfieldParams {
                count: 400,
                speed: 4.0,
                depth: 8.0,
                color: "#ffffffff".into(),
            },
        },
        SceneNode::Waves {
            id: "waves".into(),
            params: WavesParams {
                amplitude: 10.0,
                frequency: 2.0,
                speed: 2.0,
                color: "#66ccffff".into(),
            },
        },
        SceneNode::NoiseField {
            id: "noise".into(),
            params: NoiseFieldParams {
                scale: 4.0,
                speed: 4.0,
                color: "#aaaaaaff".into(),
            },
        },
        SceneNode::CubeWireframe {
            id: "cube".into(),
            params: CubeWireframeParams {
                speed: 4.0,
                scale: 0.8,
                color: "#ffcc00ff".into(),
            },
        },
        SceneNode::EventHorizon {
            id: "horizon".into(),
            params: EventHorizonParams {
                speed: 4.0,
                inclination: 4.0,
                roll: -6.0,
                horizon: 0.17,
                disk_extent: 6.0,
                brightness: 1.0,
                stars: 0.35,
                twinkle: 0.5,
                core_color: "#fff4e2ff".into(),
                rim_color: "#e0782cff".into(),
            },
        },
        SceneNode::EventHorizonV2 {
            id: "horizon2".into(),
            params: EventHorizonV2Params {
                speed: 3.0,
                inclination: 6.0,
                roll: -4.0,
                spin: EventHorizonSpin::Clockwise,
                horizon: 0.2,
                disk_inner: 6.0,
                disk_outer: 20.0,
                temperature: 5_200.0,
                beaming: 0.8,
                exposure: 1.0,
                stars: 0.35,
                twinkle: 0.5,
                quality: EventHorizonQuality::Low,
            },
        },
    ]
}

fn node_id(node: &SceneNode) -> String {
    match node {
        SceneNode::MatrixRain { id, .. }
        | SceneNode::Starfield { id, .. }
        | SceneNode::Waves { id, .. }
        | SceneNode::NoiseField { id, .. }
        | SceneNode::CubeWireframe { id, .. }
        | SceneNode::EventHorizon { id, .. }
        | SceneNode::EventHorizonV2 { id, .. }
        | SceneNode::ImageSource { id, .. }
        | SceneNode::VideoSource { id, .. }
        | SceneNode::PointerForce { id, .. }
        | SceneNode::Composite { id, .. } => id.clone(),
        _ => unreachable!(),
    }
}

fn single(node: SceneNode, seed: u32) -> Scene {
    let output = node_id(&node);
    Scene {
        scene_version: "1.2".into(),
        seed,
        nodes: vec![node],
        edges: Vec::new(),
        output,
        controls: Vec::new(),
        program: None,
    }
}

fn cache() -> CacheContext {
    CacheContext {
        grid: GridSize::new(COLUMNS, ROWS),
        source_generation: 1,
        font_fingerprint: 5,
        timeline_epoch: 0,
    }
}

fn execute<A: RasterAssets>(
    executor: &mut SceneExecutor,
    sources: &mut BundledSources<'_, A>,
    time_millis: u64,
) -> Result<CharFrame, Error> {
    let cancel = CancellationToken::new();
    executor.execute(
        &ExecutionContext {
            cache: cache(),
            time_millis,
            budget: &BUDGET,
            cancellation: &cancel,
        },
        sources,
    )
}

fn program(scene: &Scene) -> SceneProgram {
    compile_scene(scene.clone(), &BUDGET).unwrap()
}

fn budget() -> SceneResourceBudget {
    SceneResourceBudget::new(64 * 1024 * 1024)
}

#[test]
fn every_generator_node_renders_animated_validated_frames() {
    let table = table();
    for node in generator_nodes() {
        let kind = node.kind_name();
        let scene = single(node, 9);
        let mut sources = BundledSources::generators_only(&scene, &table, budget()).unwrap();
        assert_eq!(sources.source_count(), 1);
        let mut executor = SceneExecutor::new(program(&scene));
        let mut hashes = Vec::new();
        for frame in 0..40_u64 {
            let output = execute(&mut executor, &mut sources, frame * 50)
                .unwrap_or_else(|error| panic!("{kind} failed: {error:?}"));
            assert_eq!(output.grid(), GridSize::new(COLUMNS, ROWS), "{kind}");
            hashes.push(output.content_hash());
        }
        assert_eq!(sources.live_generators(), 1, "{kind}");
        hashes.dedup();
        assert!(hashes.len() > 1, "{kind} must animate through the adapter");
    }
}

#[test]
fn generator_output_is_a_deterministic_function_of_seed_and_time_sequence() {
    let table = table();
    for node in generator_nodes() {
        let kind = node.kind_name();
        let run = |seed: u32| {
            let scene = single(node.clone(), seed);
            let mut sources = BundledSources::generators_only(&scene, &table, budget()).unwrap();
            let mut executor = SceneExecutor::new(program(&scene));
            (0..25_u64)
                .map(|frame| {
                    execute(&mut executor, &mut sources, frame * 33)
                        .unwrap()
                        .content_hash()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(run(9), run(9), "{kind} must be deterministic");
        if !matches!(
            kind,
            "cube-wireframe" | "waves" | "event-horizon" | "event-horizon-v2"
        ) {
            // Seeded generators diverge with the scene seed.
            assert_ne!(run(9), run(10), "{kind} must depend on the scene seed");
        }
    }
}

#[test]
fn seeks_and_rewinds_rebuild_instead_of_running_unbounded_catch_up() {
    let table = table();
    let scene = single(generator_nodes().remove(0), 3);
    let fresh_at = |time: u64| {
        let mut sources = BundledSources::generators_only(&scene, &table, budget()).unwrap();
        let mut executor = SceneExecutor::new(program(&scene));
        execute(&mut executor, &mut sources, time).unwrap()
    };

    let mut sources = BundledSources::generators_only(&scene, &table, budget()).unwrap();
    let mut executor = SceneExecutor::new(program(&scene));
    execute(&mut executor, &mut sources, 0).unwrap();
    execute(&mut executor, &mut sources, 1_000).unwrap();

    // A one-hour seek is far beyond the catch-up window: it rebuilds at the target time.
    let hour = 3_600_000;
    assert!(hour * 60 / 1_000 > MAX_SOURCE_CATCH_UP_STEPS);
    let started = Instant::now();
    let sought = execute(&mut executor, &mut sources, hour).unwrap();
    assert!(
        started.elapsed().as_secs() < 5,
        "seek must not catch up an hour"
    );
    assert_eq!(sought, fresh_at(hour));

    // Time running backwards rebuilds too, matching a fresh start at that time.
    let rewound = execute(&mut executor, &mut sources, 500).unwrap();
    assert_eq!(rewound, fresh_at(500));

    // Release drops every prepared runtime; the next execution starts cold.
    sources.release();
    assert_eq!(sources.live_generators(), 0);
    assert_eq!(
        execute(&mut executor, &mut sources, 500).unwrap(),
        fresh_at(500)
    );
}

#[test]
fn grid_change_rebuilds_the_generator_at_the_new_size() {
    let table = table();
    let scene = single(generator_nodes().remove(2), 1);
    let mut sources = BundledSources::generators_only(&scene, &table, budget()).unwrap();
    let mut executor = SceneExecutor::new(program(&scene));
    execute(&mut executor, &mut sources, 0).unwrap();
    let cancel = CancellationToken::new();
    let smaller = executor
        .execute(
            &ExecutionContext {
                cache: CacheContext {
                    grid: GridSize::new(12, 6),
                    ..cache()
                },
                time_millis: 16,
                budget: &BUDGET,
                cancellation: &cancel,
            },
            &mut sources,
        )
        .unwrap();
    assert_eq!(smaller.grid(), GridSize::new(12, 6));
}

/// Non-blank cells in the outer quarter columns on each side of `frame`.
fn outer_cells(frame: &CharFrame) -> usize {
    let columns = frame.grid().columns() as usize;
    frame
        .cells()
        .iter()
        .enumerate()
        .filter(|(index, cell)| {
            let column = index % columns;
            cell.ch != ' ' && (column < columns / 4 || column >= columns - columns / 4)
        })
        .count()
}

#[test]
fn viewport_switches_generators_to_the_hosted_layout() {
    let table = table();
    let scene = single(generator_nodes().remove(1), 4);
    let run = |viewport: Option<SceneViewport>| {
        let mut sources = BundledSources::generators_only(&scene, &table, budget()).unwrap();
        sources.set_viewport(viewport);
        let mut executor = SceneExecutor::new(program(&scene));
        let mut last = None;
        for frame in 0..30_u64 {
            last = Some(execute(&mut executor, &mut sources, frame * 100).unwrap());
        }
        last.unwrap()
    };
    // The grid fills a viewport of exactly its native cell size (8 x 12 pixel cells).
    let native = SceneViewport::new(COLUMNS * 8, ROWS * 12).unwrap();
    let legacy = run(None);
    let hosted = run(Some(native));
    assert_ne!(
        legacy, hosted,
        "the hosted layout must change the projection"
    );
    assert_eq!(
        hosted,
        run(Some(native)),
        "hosted output stays deterministic"
    );
    // Legacy cell space spreads stars over a square of the shorter side only; the hosted cover
    // frame reaches the outer columns of a wide grid.
    assert!(
        outer_cells(&hosted) > outer_cells(&legacy),
        "hosted {} vs legacy {}",
        outer_cells(&hosted),
        outer_cells(&legacy)
    );

    let mut sources = BundledSources::generators_only(&scene, &table, budget()).unwrap();
    let mut executor = SceneExecutor::new(program(&scene));
    assert_eq!(sources.viewport(), None);
    execute(&mut executor, &mut sources, 0).unwrap();
    assert_eq!(sources.live_generators(), 1);
    // Re-attaching the same viewport keeps the prepared runtime; a change releases it.
    sources.set_viewport(None);
    assert_eq!(sources.live_generators(), 1);
    sources.set_viewport(Some(native));
    assert_eq!(sources.viewport(), Some(native));
    assert_eq!(sources.live_generators(), 0);
    execute(&mut executor, &mut sources, 0).unwrap();
    assert_eq!(sources.live_generators(), 1);
    sources.set_viewport(Some(native));
    assert_eq!(sources.live_generators(), 1);

    // A viewport whose implied cell aspect is out of range fails the execution, holding nothing.
    sources.set_viewport(SceneViewport::new(COLUMNS * 8, 2));
    assert!(execute(&mut executor, &mut sources, 100).is_err());
    assert_eq!(sources.live_generators(), 0);
}

#[test]
fn generator_preparation_respects_the_resource_budget() {
    let table = table();
    let scene = single(generator_nodes().remove(1), 1);
    let mut sources =
        BundledSources::generators_only(&scene, &table, SceneResourceBudget::new(64)).unwrap();
    let mut executor = SceneExecutor::new(program(&scene));
    assert!(matches!(
        execute(&mut executor, &mut sources, 0),
        Err(Error::BudgetExceeded(_))
    ));
    assert_eq!(sources.live_generators(), 0);
}

fn gradient(width: u32, height: u32, invert: bool) -> ApprovedRaster {
    let mut pixels = Vec::new();
    for _y in 0..height {
        for x in 0..width {
            let mut value = u8::try_from(x * 255 / (width - 1)).unwrap();
            if invert {
                value = 255 - value;
            }
            pixels.extend_from_slice(&[value, value, value, 255]);
        }
    }
    ApprovedRaster::rgba8(width, height, pixels).unwrap()
}

/// Cell-sized checkerboard (8x12 px cells) so any displacement changes glyphs.
fn checker() -> ApprovedRaster {
    let (width, height) = (COLUMNS * 8, ROWS * 12);
    let mut pixels = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let value = if (x / 8 + y / 12) % 2 == 0 { 0 } else { 255 };
            pixels.extend_from_slice(&[value, value, value, 255]);
        }
    }
    ApprovedRaster::rgba8(width, height, pixels).unwrap()
}

fn flat(width: u32, height: u32, value: u8) -> ApprovedRaster {
    ApprovedRaster::rgba8(
        width,
        height,
        [value, value, value, 255].repeat((width * height) as usize),
    )
    .unwrap()
}

fn raster_scene(node: SceneNode) -> Scene {
    single(node, 1)
}

fn image(path: &str) -> SceneNode {
    SceneNode::ImageSource {
        id: "img".into(),
        params: PathParams { path: path.into() },
    }
}

fn video(path: &str) -> SceneNode {
    SceneNode::VideoSource {
        id: "vid".into(),
        params: PathParams { path: path.into() },
    }
}

fn row_glyphs(frame: &CharFrame, row: u32) -> String {
    let start = (row * frame.grid().columns()) as usize;
    frame.cells()[start..start + frame.grid().columns() as usize]
        .iter()
        .map(|cell| cell.ch)
        .collect()
}

#[test]
fn image_source_runs_the_shared_conversion_over_an_approved_raster() {
    let table = table();
    let mut assets = ApprovedRasterAssets::default();
    assets
        .approve_image("assets/gradient.png", gradient(256, 144, false))
        .unwrap();
    assert!(assets.retained_bytes() > 0);
    let scene = raster_scene(image("assets/gradient.png"));
    let mut sources = BundledSources::new(&scene, &table, budget(), assets).unwrap();
    let mut executor = SceneExecutor::new(program(&scene));
    let frame = execute(&mut executor, &mut sources, 0).unwrap();
    assert_eq!(frame.grid(), GridSize::new(COLUMNS, ROWS));
    // A dark-to-light gradient converts to sparse glyphs on the left and dense on the right.
    let row = row_glyphs(&frame, ROWS / 2);
    assert_ne!(row.chars().next(), row.chars().last(), "row: {row:?}");
    assert!(sources.raster_cache_bytes() > 0);

    // Repeating the same frame reuses the stage cache and yields identical cells.
    assert_eq!(execute(&mut executor, &mut sources, 16).unwrap(), frame);

    // A different approved raster under the same handle changes the output.
    sources
        .assets_mut()
        .approve_image("assets/gradient.png", gradient(256, 144, true))
        .unwrap();
    assert_ne!(execute(&mut executor, &mut sources, 32).unwrap(), frame);

    // Revoking the approval makes the node fail closed; nothing is read from disk.
    assert!(sources.assets_mut().revoke("assets/gradient.png"));
    assert!(matches!(
        execute(&mut executor, &mut sources, 48),
        Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat))
    ));
}

#[test]
fn raster_nodes_never_escape_the_approved_asset_store() {
    let table = table();
    // Without approved assets every raster node is unsupported.
    let scene = raster_scene(image("assets/missing.png"));
    let mut sources = BundledSources::generators_only(&scene, &table, budget()).unwrap();
    let mut executor = SceneExecutor::new(program(&scene));
    assert!(matches!(
        execute(&mut executor, &mut sources, 0),
        Err(Error::Unsupported(_))
    ));

    // Handles are package-relative: traversal, absolute, drive and scheme forms are refused.
    let mut assets = ApprovedRasterAssets::default();
    for handle in [
        "../secret.png",
        "/etc/passwd",
        "C:/Windows/win.ini",
        "\\\\server\\share\\a.png",
        "https://example.invalid/a.png",
        "assets/./a.png",
        "",
    ] {
        assert!(
            assets.approve_image(handle, flat(4, 4, 0)).is_err(),
            "{handle:?} must be refused"
        );
    }
    assert!(assets.is_empty());

    // A still approved under a handle cannot be read as a video and vice versa.
    assets.approve_image("assets/a.png", flat(4, 4, 0)).unwrap();
    assert!(matches!(
        assets.raster(RasterRequest {
            asset: "assets/a.png",
            kind: RasterKind::Video,
            time_millis: 0
        }),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    ));

    // The store is bounded by bytes.
    let mut small = ApprovedRasterAssets::new(100);
    assert!(
        small
            .approve_image("assets/big.png", flat(8, 8, 0))
            .is_err()
    );
    assert_eq!(small.retained_bytes(), 0);
}

#[test]
fn video_source_picks_the_frame_at_the_timeline_position_and_loops() {
    let table = table();
    let mut assets = ApprovedRasterAssets::default();
    assets
        .approve_video(
            "assets/clip.mp4",
            vec![(100, flat(64, 36, 0)), (100, flat(64, 36, 255))],
        )
        .unwrap();
    let scene = raster_scene(video("assets/clip.mp4"));
    let mut sources = BundledSources::new(&scene, &table, budget(), assets).unwrap();
    let mut executor = SceneExecutor::new(program(&scene));
    let dark = execute(&mut executor, &mut sources, 10).unwrap();
    let light = execute(&mut executor, &mut sources, 150).unwrap();
    assert_ne!(dark, light);
    // The clip loops: 210 ms shows the first frame again.
    assert_eq!(execute(&mut executor, &mut sources, 210).unwrap(), dark);

    // Invalid clips are refused before they are stored.
    let mut assets = ApprovedRasterAssets::default();
    assert!(
        assets
            .approve_video("assets/empty.mp4", Vec::new())
            .is_err()
    );
    assert!(
        assets
            .approve_video("assets/zero.mp4", vec![(0, flat(4, 4, 0))])
            .is_err()
    );
    assert!(
        assets
            .approve_video(
                "assets/mixed.mp4",
                vec![(10, flat(4, 4, 0)), (10, flat(8, 4, 0))]
            )
            .is_err()
    );
}

#[test]
fn approved_raster_rejects_malformed_buffers() {
    assert!(ApprovedRaster::rgba8(0, 4, Vec::new()).is_err());
    assert!(ApprovedRaster::rgba8(2, 2, vec![0; 15]).is_err());
    let a = flat(2, 2, 10);
    let b = flat(2, 2, 11);
    assert_ne!(a.key(), b.key());
    assert_eq!(a.key(), flat(2, 2, 10).key());
}

#[test]
fn composed_graph_runs_generators_rasters_and_reactions_end_to_end() {
    let table = table();
    let mut assets = ApprovedRasterAssets::default();
    assets
        .approve_image("assets/gradient.png", checker())
        .unwrap();
    let scene = Scene {
        scene_version: "1.0".into(),
        seed: 21,
        nodes: vec![
            image("assets/gradient.png"),
            generator_nodes().remove(0),
            SceneNode::Composite {
                id: "mix".into(),
                params: CompositeParams {
                    mode: CompositeMode::Over,
                    opacity: 0.75,
                },
            },
            SceneNode::PointerForce {
                id: "force".into(),
                params: PointerForceParams {
                    mode: PointerForceMode::Repel,
                    radius_cells: 6.0,
                    strength: 1.0,
                },
            },
        ],
        edges: vec![
            SceneEdge {
                from: "img".into(),
                to: "mix".into(),
                slot: 0,
            },
            SceneEdge {
                from: "rain".into(),
                to: "mix".into(),
                slot: 1,
            },
            SceneEdge {
                from: "mix".into(),
                to: "force".into(),
                slot: 0,
            },
        ],
        output: "force".into(),
        controls: Vec::new(),
        program: None,
    };
    let mut sources = BundledSources::new(&scene, &table, budget(), assets).unwrap();
    assert_eq!(sources.source_count(), 2);
    let cancel = CancellationToken::new();
    let run = |sources: &mut BundledSources<'_, ApprovedRasterAssets>,
               executor: &mut SceneExecutor,
               time: u64,
               feeds: &ReactionFeeds<'_>| {
        executor
            .execute_with_feeds(
                &ExecutionContext {
                    cache: cache(),
                    time_millis: time,
                    budget: &BUDGET,
                    cancellation: &cancel,
                },
                feeds,
                sources,
            )
            .unwrap()
    };
    let mut plain = SceneExecutor::new(program(&scene));
    let mut reacting = SceneExecutor::new(program(&scene));
    let mut plain_sources = BundledSources::new(&scene, &table, budget(), {
        let mut assets = ApprovedRasterAssets::default();
        assets
            .approve_image("assets/gradient.png", checker())
            .unwrap();
        assets
    })
    .unwrap();
    let feeds = ReactionFeeds {
        pointer: Some(PointerFeedSample {
            position: Some(NormalizedPoint::new(1 << 15, 1 << 15)),
            reset: false,
        }),
        ..ReactionFeeds::NONE
    };
    let mut differed = false;
    for frame in 0..30_u64 {
        let a = run(
            &mut plain_sources,
            &mut plain,
            frame * 16,
            &ReactionFeeds::NONE,
        );
        let b = run(&mut sources, &mut reacting, frame * 16, &feeds);
        assert_eq!(a.grid(), b.grid());
        differed |= a != b;
    }
    assert!(differed, "the pointer reaction changes the composed frame");
    assert_eq!(sources.live_generators(), 1);
}

#[test]
fn adapter_rejects_requests_that_do_not_match_the_scene() {
    let table = table();
    let scene = single(generator_nodes().remove(0), 1);
    let other = single(generator_nodes().remove(1), 1);
    // Executing a program against adapters built for a different scene fails closed.
    let mut sources = BundledSources::generators_only(&other, &table, budget()).unwrap();
    let mut executor = SceneExecutor::new(program(&scene));
    assert!(execute(&mut executor, &mut sources, 0).is_err());
}
