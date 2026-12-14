use ascii_core::{Budget, BudgetKind, CancellationToken, Error, GridSize, MalformedReason};
use ascii_package::{
    CompositeMode, CompositeParams, GlyphColorParams, PathParams, Scene, SceneEdge, SceneNode,
    SolidParams, StarfieldParams, TrailsParams,
};
use ascii_scene::{
    CacheContext, CharCell, CharFrame, ExecutionContext, FrameSourceProvider, NoSources,
    SceneExecutor, SourceRequest, compile_scene, compile_scene_diagnosed,
};

const BUDGET: Budget = Budget::new(1 << 24, 1 << 24, 1 << 24);

fn solid(id: &str, color: &str) -> SceneNode {
    SceneNode::Solid {
        id: id.into(),
        params: SolidParams {
            color: color.into(),
        },
    }
}
fn glyph(id: &str, strength: f64) -> SceneNode {
    SceneNode::GlyphColor {
        id: id.into(),
        params: GlyphColorParams {
            color: "#ff0000ff".into(),
            strength,
        },
    }
}
fn trails(id: &str, decay: f64) -> SceneNode {
    SceneNode::Trails {
        id: id.into(),
        params: TrailsParams { decay },
    }
}
fn composite(id: &str) -> SceneNode {
    SceneNode::Composite {
        id: id.into(),
        params: CompositeParams {
            mode: CompositeMode::Over,
            opacity: 1.0,
        },
    }
}
fn image(id: &str) -> SceneNode {
    SceneNode::ImageSource {
        id: id.into(),
        params: PathParams {
            path: "assets/a.png".into(),
        },
    }
}
fn edge(from: &str, to: &str, slot: u8) -> SceneEdge {
    SceneEdge {
        from: from.into(),
        to: to.into(),
        slot,
    }
}
fn scene(nodes: Vec<SceneNode>, edges: Vec<SceneEdge>, output: &str) -> Scene {
    Scene {
        scene_version: "1.0".into(),
        seed: 7,
        nodes,
        edges,
        output: output.into(),
        controls: Vec::new(),
        program: None,
    }
}
fn chain(count: usize) -> Scene {
    let mut nodes = vec![solid("n000", "#112233ff")];
    let mut edges = Vec::new();
    for index in 1..count {
        nodes.push(glyph(&format!("n{index:03}"), 0.5));
        edges.push(edge(
            &format!("n{:03}", index - 1),
            &format!("n{index:03}"),
            0,
        ));
    }
    scene(nodes, edges, &format!("n{:03}", count - 1))
}
fn location(scene: Scene) -> String {
    compile_scene_diagnosed(scene, &BUDGET)
        .unwrap_err()
        .location
}
fn cache(columns: u32, rows: u32) -> CacheContext {
    CacheContext {
        grid: GridSize::new(columns, rows),
        source_generation: 1,
        font_fingerprint: 9,
        timeline_epoch: 0,
    }
}
fn run(program: ascii_scene::SceneProgram, context: CacheContext) -> CharFrame {
    let cancel = CancellationToken::new();
    let mut executor = SceneExecutor::new(program);
    executor
        .execute(
            &ExecutionContext {
                cache: context,
                time_millis: 0,
                budget: &BUDGET,
                cancellation: &cancel,
            },
            &mut NoSources,
        )
        .unwrap()
}

#[test]
fn rejects_invalid_topologies_with_deterministic_locations() {
    // Missing output.
    assert_eq!(
        location(scene(vec![solid("a", "#000000ff")], vec![], "z")),
        "$.output"
    );
    // Duplicate ids.
    assert_eq!(
        location(scene(
            vec![solid("a", "#000000ff"), solid("a", "#000000ff")],
            vec![],
            "a"
        )),
        "$.nodes"
    );
    // Missing edge endpoint.
    assert_eq!(
        location(scene(
            vec![solid("a", "#000000ff")],
            vec![edge("a", "q", 0)],
            "a"
        )),
        "$.edges[0]"
    );
    // Cycle.
    let cycle = scene(
        vec![glyph("a", 0.5), glyph("b", 0.5)],
        vec![edge("a", "b", 0), edge("b", "a", 0)],
        "a",
    );
    assert_eq!(location(cycle), "$.edges");
    // Duplicate destination slot.
    let dup = scene(
        vec![
            solid("a", "#000000ff"),
            solid("b", "#000000ff"),
            glyph("g", 0.5),
        ],
        vec![edge("a", "g", 0), edge("b", "g", 0)],
        "g",
    );
    assert_eq!(location(dup), "$.edges[1]");
    // Unreachable node.
    let unreachable = scene(
        vec![solid("a", "#000000ff"), solid("b", "#000000ff")],
        vec![],
        "a",
    );
    assert_eq!(location(unreachable), "$.nodes");
    // Arity: generator with an input, unary without, composite with one input.
    assert_eq!(
        location(scene(
            vec![solid("a", "#000000ff"), solid("b", "#000000ff")],
            vec![edge("a", "b", 0)],
            "b"
        )),
        "$.edges[0]"
    );
    assert_eq!(
        location(scene(vec![glyph("g", 0.5)], vec![], "g")),
        "$.edges"
    );
    let one_input = scene(
        vec![solid("a", "#000000ff"), composite("c")],
        vec![edge("a", "c", 0)],
        "c",
    );
    assert_eq!(location(one_input), "$.edges");
    // Repeated compilation is deterministic.
    let a = compile_scene_diagnosed(scene(vec![glyph("g", 0.5)], vec![], "g"), &BUDGET);
    let b = compile_scene_diagnosed(scene(vec![glyph("g", 0.5)], vec![], "g"), &BUDGET);
    assert_eq!(a, b);
}

#[test]
fn node_and_edge_bounds_are_checked_before_resource_fit() {
    let program = compile_scene(chain(128), &BUDGET).unwrap();
    assert_eq!(program.nodes().len(), 128);
    // 128 nodes only fit if the aggregate budget fits.
    let tiny = Budget::new(1 << 24, 1 << 24, 127);
    assert_eq!(
        compile_scene(chain(128), &tiny),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    let tiny_bytes = Budget::new(64, 1 << 24, 1 << 24);
    assert_eq!(
        compile_scene(chain(128), &tiny_bytes),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    // 129 nodes reject without being walked.
    let invalid = Error::Malformed(MalformedReason::InvalidConfiguration);
    assert_eq!(compile_scene(chain(129), &BUDGET), Err(invalid));
    assert_eq!(location(chain(129)), "$.nodes");
    // 257 edges reject.
    let mut over = chain(2);
    over.edges = (0..257).map(|_| edge("n000", "n001", 0)).collect();
    assert_eq!(location(over), "$.edges");
    // Zero nodes reject.
    assert_eq!(location(scene(vec![], vec![], "a")), "$.nodes");
}

#[test]
fn execution_is_deterministic_and_order_changes_cache_identity() {
    // Noncommutative effects: trails then glyph-color vs glyph-color then trails.
    let a = scene(
        vec![solid("s", "#336699ff"), trails("t", 0.5), glyph("g", 0.5)],
        vec![edge("s", "t", 0), edge("t", "g", 0)],
        "g",
    );
    let b = scene(
        vec![solid("s", "#336699ff"), trails("t", 0.5), glyph("g", 0.5)],
        vec![edge("s", "g", 0), edge("g", "t", 0)],
        "t",
    );
    let pa = compile_scene(a.clone(), &BUDGET).unwrap();
    let pa2 = compile_scene(a, &BUDGET).unwrap();
    let pb = compile_scene(b, &BUDGET).unwrap();
    assert_eq!(pa.structure_key(), pa2.structure_key());
    assert_ne!(pa.structure_key(), pb.structure_key());
    let context = cache(4, 3);
    assert_ne!(pa.cache_key(&context), pb.cache_key(&context));
    assert_eq!(pa.cache_key(&context), pa2.cache_key(&context));
    assert_eq!(
        run(pa, context).content_hash(),
        run(pa2, context).content_hash()
    );
    // Cache key depends on grid, generation, font and epoch.
    let base = pb.cache_key(&context);
    for changed in [
        cache(5, 3),
        CacheContext {
            source_generation: 2,
            ..context
        },
        CacheContext {
            font_fingerprint: 10,
            ..context
        },
        CacheContext {
            timeline_epoch: 1,
            ..context
        },
    ] {
        assert_ne!(pb.cache_key(&changed), base);
    }
    // Reordering that changes the colour result changes output cells too.
    let order_one = scene(
        vec![
            solid("a", "#ff0000ff"),
            solid("b", "#0000ffff"),
            composite("c"),
        ],
        vec![edge("a", "c", 0), edge("b", "c", 1)],
        "c",
    );
    let order_two = scene(
        vec![
            solid("a", "#ff0000ff"),
            solid("b", "#0000ffff"),
            composite("c"),
        ],
        vec![edge("b", "c", 0), edge("a", "c", 1)],
        "c",
    );
    let one = compile_scene(order_one, &BUDGET).unwrap();
    let two = compile_scene(order_two, &BUDGET).unwrap();
    assert_ne!(one.structure_key(), two.structure_key());
    let frame_one = run(one, context);
    let frame_two = run(two, context);
    assert_ne!(frame_one.content_hash(), frame_two.content_hash());
    // Overlay slot 1 wins: slot 1 is blue in the first scene.
    assert_eq!(frame_one.cells()[0].bg[2], 255);
    assert_eq!(frame_two.cells()[0].bg[0], 255);
}

#[test]
fn raster_sources_use_the_provider_and_return_validated_frames() {
    struct Provider(Vec<String>);
    impl FrameSourceProvider for Provider {
        fn render(&mut self, request: SourceRequest<'_>) -> Result<CharFrame, Error> {
            self.0.push(format!("{}:{:?}", request.kind, request.asset));
            CharFrame::try_new(
                request.grid,
                vec![
                    CharCell {
                        ch: '#',
                        fg: [1, 2, 3, 255],
                        bg: [0; 4]
                    };
                    usize::try_from(request.grid.cell_count()).unwrap()
                ],
            )
        }
    }
    let program = compile_scene(scene(vec![image("i")], vec![], "i"), &BUDGET).unwrap();
    let cancel = CancellationToken::new();
    let mut executor = SceneExecutor::new(program);
    let mut provider = Provider(Vec::new());
    let frame = executor
        .execute(
            &ExecutionContext {
                cache: cache(3, 2),
                time_millis: 5,
                budget: &BUDGET,
                cancellation: &cancel,
            },
            &mut provider,
        )
        .unwrap();
    assert_eq!(
        provider.0,
        vec!["image-source:Some(\"assets/a.png\")".to_string()]
    );
    assert_eq!(frame.cells().len(), 6);
    // A provider returning a wrong-sized frame is rejected, not trusted.
    struct Wrong;
    impl FrameSourceProvider for Wrong {
        fn render(&mut self, _: SourceRequest<'_>) -> Result<CharFrame, Error> {
            CharFrame::try_new(GridSize::new(1, 1), vec![CharCell::BLANK])
        }
    }
    let program = compile_scene(scene(vec![image("i")], vec![], "i"), &BUDGET).unwrap();
    let mut executor = SceneExecutor::new(program);
    assert!(
        executor
            .execute(
                &ExecutionContext {
                    cache: cache(3, 2),
                    time_millis: 0,
                    budget: &BUDGET,
                    cancellation: &cancel
                },
                &mut Wrong,
            )
            .is_err()
    );
    // Without an approved provider a raster node cannot touch files; it is unsupported.
    let program = compile_scene(scene(vec![image("i")], vec![], "i"), &BUDGET).unwrap();
    let mut executor = SceneExecutor::new(program);
    assert!(matches!(
        executor.execute(
            &ExecutionContext {
                cache: cache(3, 2),
                time_millis: 0,
                budget: &BUDGET,
                cancellation: &cancel
            },
            &mut NoSources,
        ),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn budget_rejects_before_allocation_and_suggests_cheaper_grid() {
    let program = compile_scene(chain(4), &BUDGET).unwrap();
    let small = Budget::new(1 << 24, 1 << 24, 4 * 100);
    let failure = program.fit(GridSize::new(20, 20), &small).unwrap_err();
    assert_eq!(failure.error, Error::BudgetExceeded(BudgetKind::WorkUnits));
    assert!(failure.cheaper_grid_percent.is_some());
    assert!(program.fit(GridSize::new(10, 10), &small).is_ok());
    // Impossible dimensions fail typed, with no cheaper hint.
    let huge = program
        .fit(GridSize::new(100_000, 100_000), &BUDGET)
        .unwrap_err();
    assert_eq!(huge.cheaper_grid_percent, None);
    assert!(matches!(huge.error, Error::Malformed(_)));
    // Execution enforces the same check and a cancelled token yields Cancelled.
    let cancel = CancellationToken::new();
    let mut executor = SceneExecutor::new(program);
    let over = executor.execute(
        &ExecutionContext {
            cache: cache(20, 20),
            time_millis: 0,
            budget: &small,
            cancellation: &cancel,
        },
        &mut NoSources,
    );
    assert_eq!(over, Err(Error::BudgetExceeded(BudgetKind::WorkUnits)));
    cancel.cancel();
    let cancelled = executor.execute(
        &ExecutionContext {
            cache: cache(2, 2),
            time_millis: 0,
            budget: &BUDGET,
            cancellation: &cancel,
        },
        &mut NoSources,
    );
    assert_eq!(cancelled, Err(Error::Cancelled));
    assert_eq!(executor.retained_frames(), 0);
}

#[test]
fn trails_history_is_released_when_the_cache_scope_changes() {
    let graph = scene(
        vec![solid("s", "#336699ff"), trails("t", 0.5)],
        vec![edge("s", "t", 0)],
        "t",
    );
    let mut executor = SceneExecutor::new(compile_scene(graph, &BUDGET).unwrap());
    let cancel = CancellationToken::new();
    let mut go = |context: CacheContext| {
        executor
            .execute(
                &ExecutionContext {
                    cache: context,
                    time_millis: 0,
                    budget: &BUDGET,
                    cancellation: &cancel,
                },
                &mut NoSources,
            )
            .unwrap();
    };
    go(cache(2, 2));
    assert_eq!(executor.retained_frames(), 1);
    executor.invalidate();
    assert_eq!(executor.retained_frames(), 0);
}

#[test]
fn invalid_candidate_graphs_leave_the_active_program_unmodified() {
    // The active wallpaper: a trails graph with retained history, mirrored by a
    // control executor that never sees a candidate.
    let active_graph = || {
        scene(
            vec![solid("s", "#336699ff"), trails("t", 0.5)],
            vec![edge("s", "t", 0)],
            "t",
        )
    };
    let cancel = CancellationToken::new();
    let step = |executor: &mut SceneExecutor, time_millis: u64, budget: &Budget| {
        executor.execute(
            &ExecutionContext {
                cache: cache(6, 4),
                time_millis,
                budget,
                cancellation: &cancel,
            },
            &mut NoSources,
        )
    };
    let mut active = SceneExecutor::new(compile_scene(active_graph(), &BUDGET).unwrap());
    let mut control = SceneExecutor::new(compile_scene(active_graph(), &BUDGET).unwrap());
    for time in [0, 16, 33] {
        assert_eq!(
            step(&mut active, time, &BUDGET),
            step(&mut control, time, &BUDGET)
        );
    }
    let retained = active.retained_bytes();
    assert_eq!(active.retained_frames(), 1);

    // A structurally invalid candidate never produces a program to swap in.
    let cycle = scene(
        vec![solid("s", "#000000ff"), glyph("a", 0.5), glyph("b", 0.5)],
        vec![edge("s", "a", 0), edge("a", "b", 0), edge("b", "a", 0)],
        "b",
    );
    assert!(compile_scene(cycle, &BUDGET).is_err());
    // A candidate that compiles but does not fit the host budget fails before it
    // allocates, and dropping it releases everything it held.
    let small = Budget::new(1 << 24, 1 << 24, 4);
    let mut candidate = SceneExecutor::new(compile_scene(chain(8), &BUDGET).unwrap());
    assert_eq!(
        step(&mut candidate, 50, &small),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    assert_eq!(candidate.retained_frames(), 0);
    assert_eq!(candidate.retained_bytes(), 0);
    drop(candidate);

    // The active program is untouched: same retained history, and its next
    // frames match the control that never saw a candidate.
    assert_eq!(active.retained_bytes(), retained);
    for time in [50, 66, 83] {
        assert_eq!(
            step(&mut active, time, &BUDGET),
            step(&mut control, time, &BUDGET)
        );
    }
}

#[test]
fn closed_model_has_no_typed_ports_or_code_and_reaction_nodes_pass_through() {
    // Reaction node with a missing feed returns exactly its input.
    let graph = scene(
        vec![
            solid("s", "#336699ff"),
            SceneNode::PointerForce {
                id: "p".into(),
                params: ascii_package::PointerForceParams {
                    mode: ascii_package::PointerForceMode::Attract,
                    radius_cells: 3.0,
                    strength: 1.0,
                },
            },
        ],
        vec![edge("s", "p", 0)],
        "p",
    );
    let direct = scene(vec![solid("s", "#336699ff")], vec![], "s");
    let context = cache(3, 3);
    assert_eq!(
        run(compile_scene(graph, &BUDGET).unwrap(), context),
        run(compile_scene(direct, &BUDGET).unwrap(), context)
    );
    // Invalid colour parameters are rejected at compile time with a location.
    let bad = scene(vec![solid("s", "red")], vec![], "s");
    assert_eq!(location(bad), "$.nodes[0].params");
    // Unused import guard for generator kinds.
    let _ = StarfieldParams {
        count: 1,
        speed: 1.0,
        depth: 1.0,
        color: "#000000ff".into(),
    };
}
