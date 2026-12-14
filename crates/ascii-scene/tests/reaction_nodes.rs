//! Live draft-v1 reaction nodes (FX-001): `pointer-force`, `click-ripple` and `window-avoid`.
//!
//! Each node consumes only an already consented, scope-filtered feed handed in by the host. A
//! missing feed is an exact pass-through and drops all retained interaction state.

use ascii_core::{Budget, CancellationToken, Error, GridSize};
use ascii_package::{
    ClickRippleParams, PointerForceMode, PointerForceParams, Scene, SceneEdge, SceneNode,
    WindowAvoidParams,
};
use ascii_scene::{
    CacheContext, CharCell, CharFrame, ClickEvent, ClickFeed, ExecutionContext,
    FrameSourceProvider, NormalizedPoint, PointerFeedSample, ReactionFeeds, SceneExecutor,
    SourceRequest, WindowFeed, WindowFeedSample, WindowObstacle, WindowRect, compile_scene,
};

const BUDGET: Budget = Budget::new(1 << 24, 1 << 24, 1 << 24);
const GLYPHS: [char; 6] = ['.', ':', '-', '=', '+', '#'];

/// Approved test provider: a deterministic textured frame so displacement is visible.
struct Pattern;

impl FrameSourceProvider for Pattern {
    fn render(&mut self, request: SourceRequest<'_>) -> Result<CharFrame, Error> {
        let columns = request.grid.columns();
        let cells = (0..request.grid.cell_count())
            .map(|index| {
                let index = u32::try_from(index).unwrap();
                let (x, y) = (index % columns, index / columns);
                let tone = u8::try_from((x * 7 + y * 13) % 256).unwrap();
                CharCell {
                    ch: GLYPHS[((x + 2 * y) % 6) as usize],
                    fg: [tone, 255 - tone, 128, 255],
                    bg: [0, 0, 0, 255],
                }
            })
            .collect();
        CharFrame::try_new(request.grid, cells)
    }
}

fn source() -> SceneNode {
    SceneNode::ImageSource {
        id: "src".into(),
        params: ascii_package::PathParams {
            path: "assets/pattern.png".into(),
        },
    }
}

fn graph(reaction: SceneNode) -> Scene {
    let id = match &reaction {
        SceneNode::PointerForce { id, .. }
        | SceneNode::ClickRipple { id, .. }
        | SceneNode::WindowAvoid { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    Scene {
        scene_version: "1.0".into(),
        seed: 11,
        nodes: vec![source(), reaction],
        edges: vec![SceneEdge {
            from: "src".into(),
            to: id.clone(),
            slot: 0,
        }],
        output: id,
        controls: Vec::new(),
        program: None,
    }
}

fn pointer_force(mode: PointerForceMode) -> SceneNode {
    SceneNode::PointerForce {
        id: "force".into(),
        params: PointerForceParams {
            mode,
            radius_cells: 8.0,
            strength: 1.0,
        },
    }
}

fn click_ripple() -> SceneNode {
    SceneNode::ClickRipple {
        id: "ripple".into(),
        params: ClickRippleParams {
            radius_cells: 10.0,
            duration_ms: 800,
            strength: 1.0,
        },
    }
}

fn window_avoid() -> SceneNode {
    SceneNode::WindowAvoid {
        id: "avoid".into(),
        params: WindowAvoidParams {
            margin_cells: 4.0,
            strength: 1.0,
        },
    }
}

fn cache() -> CacheContext {
    CacheContext {
        grid: GridSize::new(40, 20),
        source_generation: 1,
        font_fingerprint: 3,
        timeline_epoch: 0,
    }
}

fn step(
    executor: &mut SceneExecutor,
    time_millis: u64,
    feeds: &ReactionFeeds<'_>,
) -> Result<CharFrame, Error> {
    let cancel = CancellationToken::new();
    executor.execute_with_feeds(
        &ExecutionContext {
            cache: cache(),
            time_millis,
            budget: &BUDGET,
            cancellation: &cancel,
        },
        feeds,
        &mut Pattern,
    )
}

fn baseline() -> CharFrame {
    let program = compile_scene(
        Scene {
            scene_version: "1.0".into(),
            seed: 11,
            nodes: vec![source()],
            edges: Vec::new(),
            output: "src".into(),
            controls: Vec::new(),
            program: None,
        },
        &BUDGET,
    )
    .unwrap();
    step(&mut SceneExecutor::new(program), 0, &ReactionFeeds::NONE).unwrap()
}

const CENTER: NormalizedPoint = NormalizedPoint::new(1 << 15, 1 << 15);

fn pointer_at(position: NormalizedPoint) -> ReactionFeeds<'static> {
    ReactionFeeds {
        pointer: Some(PointerFeedSample {
            position: Some(position),
            reset: false,
        }),
        ..ReactionFeeds::NONE
    }
}

#[test]
fn missing_feeds_pass_every_reaction_kind_through_exactly() {
    let base = baseline();
    for reaction in [
        pointer_force(PointerForceMode::Repel),
        click_ripple(),
        window_avoid(),
    ] {
        let mut executor = SceneExecutor::new(compile_scene(graph(reaction), &BUDGET).unwrap());
        for time in [0, 16, 500] {
            assert_eq!(
                step(&mut executor, time, &ReactionFeeds::NONE).unwrap(),
                base
            );
        }
        assert_eq!(executor.live_reactions(), 0);
        assert_eq!(executor.reaction_bytes(), 0);
    }
}

#[test]
fn pointer_force_displaces_around_the_pointer_and_revocation_clears_state() {
    let base = baseline();
    for mode in [PointerForceMode::Attract, PointerForceMode::Repel] {
        let mut executor =
            SceneExecutor::new(compile_scene(graph(pointer_force(mode)), &BUDGET).unwrap());
        let feeds = pointer_at(CENTER);
        let mut reacted = None;
        for frame in 0..30_u64 {
            let output = step(&mut executor, frame * 16, &feeds).unwrap();
            if output != base {
                reacted = Some(output);
            }
        }
        let reacted = reacted.expect("pointer force changes cells near the pointer");
        // Only cells inside the radius move: the corners stay untouched.
        let corner = |frame: &CharFrame| frame.cells()[0];
        assert_eq!(corner(&reacted), corner(&base));
        assert_eq!(executor.live_reactions(), 1);
        assert!(executor.reaction_bytes() > 0);

        // Consent revoked: the very next frame is the unmodified input, with no stale impulse.
        let revoked = step(&mut executor, 30 * 16, &ReactionFeeds::NONE).unwrap();
        assert_eq!(revoked, base);
        assert_eq!(executor.live_reactions(), 0);
        assert_eq!(executor.reaction_bytes(), 0);
    }
}

#[test]
fn pointer_force_is_deterministic_for_equal_feed_sequences() {
    let run = || {
        let mut executor = SceneExecutor::new(
            compile_scene(graph(pointer_force(PointerForceMode::Repel)), &BUDGET).unwrap(),
        );
        let mut hashes = Vec::new();
        for frame in 0..20_u64 {
            let x = u16::try_from(8_000 + frame * 1_500).unwrap();
            let feeds = pointer_at(NormalizedPoint::new(x, 1 << 15));
            hashes.push(
                step(&mut executor, frame * 16, &feeds)
                    .unwrap()
                    .content_hash(),
            );
        }
        hashes
    };
    assert_eq!(run(), run());
}

#[test]
fn pointer_off_output_relaxes_back_to_the_input() {
    let base = baseline();
    let mut executor = SceneExecutor::new(
        compile_scene(graph(pointer_force(PointerForceMode::Repel)), &BUDGET).unwrap(),
    );
    for frame in 0..10_u64 {
        step(&mut executor, frame * 16, &pointer_at(CENTER)).unwrap();
    }
    let away = ReactionFeeds {
        pointer: Some(PointerFeedSample {
            position: None,
            reset: false,
        }),
        ..ReactionFeeds::NONE
    };
    let mut settled = None;
    for frame in 10..400_u64 {
        settled = Some(step(&mut executor, frame * 16, &away).unwrap());
    }
    assert_eq!(settled.unwrap(), base);
}

#[test]
fn click_ripple_reacts_only_to_qualified_clicks_and_expires() {
    let base = baseline();
    let mut executor = SceneExecutor::new(compile_scene(graph(click_ripple()), &BUDGET).unwrap());
    let unqualified = [ClickEvent {
        position: Some(CENTER),
        qualified: false,
        wheel: false,
    }];
    let feeds = ReactionFeeds {
        clicks: Some(ClickFeed {
            events: &unqualified,
        }),
        ..ReactionFeeds::NONE
    };
    // A click the host did not qualify (scope/button/consent) never creates a ripple.
    assert_eq!(step(&mut executor, 0, &feeds).unwrap(), base);
    assert_eq!(step(&mut executor, 100, &feeds).unwrap(), base);

    let qualified = [ClickEvent {
        position: Some(CENTER),
        qualified: true,
        wheel: false,
    }];
    let press = ReactionFeeds {
        clicks: Some(ClickFeed { events: &qualified }),
        ..ReactionFeeds::NONE
    };
    let idle = ReactionFeeds {
        clicks: Some(ClickFeed { events: &[] }),
        ..ReactionFeeds::NONE
    };
    step(&mut executor, 200, &press).unwrap();
    let rippling = step(&mut executor, 400, &idle).unwrap();
    assert_ne!(rippling, base, "a qualified click starts a ripple");
    assert!(executor.reaction_bytes() > 0);
    // After the declared duration the ripple is gone and the input shows through.
    assert_eq!(step(&mut executor, 1_200, &idle).unwrap(), base);

    // A wheel transition stays off: the v1 node never enables wheel reactions.
    let wheel = [ClickEvent {
        position: Some(CENTER),
        qualified: true,
        wheel: true,
    }];
    let wheel_feeds = ReactionFeeds {
        clicks: Some(ClickFeed { events: &wheel }),
        ..ReactionFeeds::NONE
    };
    step(&mut executor, 2_000, &wheel_feeds).unwrap();
    assert_eq!(step(&mut executor, 2_100, &idle).unwrap(), base);

    // Revocation mid-ripple drops the instance immediately.
    step(&mut executor, 3_000, &press).unwrap();
    assert_ne!(step(&mut executor, 3_100, &idle).unwrap(), base);
    assert_eq!(
        step(&mut executor, 3_150, &ReactionFeeds::NONE).unwrap(),
        base
    );
    assert_eq!(executor.live_reactions(), 0);
    // Re-granting starts cold: no ripple resumes from before the revocation.
    assert_eq!(step(&mut executor, 3_200, &idle).unwrap(), base);
}

#[test]
fn window_avoid_pushes_content_away_from_consented_rectangles() {
    let base = baseline();
    let mut executor = SceneExecutor::new(compile_scene(graph(window_avoid()), &BUDGET).unwrap());
    let windows = [WindowObstacle {
        token: 1,
        generation: 1,
        rect: WindowRect {
            x: 14,
            y: 6,
            width: 12,
            height: 8,
        },
        weight_q8: 255,
    }];
    let available = ReactionFeeds {
        windows: Some(WindowFeedSample {
            feed: WindowFeed::Available,
            windows: &windows,
            events: &[],
        }),
        ..ReactionFeeds::NONE
    };
    let mut reacted = None;
    for frame in 0..40_u64 {
        let output = step(&mut executor, frame * 16, &available).unwrap();
        if output != base {
            reacted = Some(output);
        }
    }
    assert!(
        reacted.is_some(),
        "a consented window displaces nearby cells"
    );
    assert!(executor.reaction_bytes() > 0);

    // A locked session clears every influence at once.
    let locked = ReactionFeeds {
        windows: Some(WindowFeedSample {
            feed: WindowFeed::Locked,
            windows: &[],
            events: &[],
        }),
        ..ReactionFeeds::NONE
    };
    assert_eq!(step(&mut executor, 40 * 16, &locked).unwrap(), base);

    // Revocation drops the retained field entirely.
    for frame in 41..60_u64 {
        step(&mut executor, frame * 16, &available).unwrap();
    }
    assert_eq!(
        step(&mut executor, 60 * 16, &ReactionFeeds::NONE).unwrap(),
        base
    );
    assert_eq!(executor.live_reactions(), 0);
}

#[test]
fn reaction_state_is_dropped_on_lock_and_invalidation_but_failed_frames_commit_nothing() {
    let mut executor = SceneExecutor::new(
        compile_scene(graph(pointer_force(PointerForceMode::Repel)), &BUDGET).unwrap(),
    );
    for frame in 0..5_u64 {
        step(&mut executor, frame * 16, &pointer_at(CENTER)).unwrap();
    }
    assert_eq!(executor.live_reactions(), 1);
    executor.clear_reactions();
    assert_eq!(executor.live_reactions(), 0);

    for frame in 0..5_u64 {
        step(&mut executor, frame * 16, &pointer_at(CENTER)).unwrap();
    }
    executor.lock();
    assert_eq!(executor.live_reactions(), 0);

    // A cancelled frame leaves the retained state exactly as it was.
    for frame in 0..5_u64 {
        step(&mut executor, frame * 16, &pointer_at(CENTER)).unwrap();
    }
    let bytes = executor.reaction_bytes();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let cancelled = executor.execute_with_feeds(
        &ExecutionContext {
            cache: cache(),
            time_millis: 200,
            budget: &BUDGET,
            cancellation: &cancel,
        },
        &pointer_at(CENTER),
        &mut Pattern,
    );
    assert!(matches!(cancelled, Err(Error::Cancelled)));
    assert_eq!(executor.reaction_bytes(), bytes);
}

#[test]
fn reduced_motion_keeps_the_frame_still_for_displacement_reactions() {
    let base = baseline();
    let mut executor = SceneExecutor::new(
        compile_scene(graph(pointer_force(PointerForceMode::Repel)), &BUDGET).unwrap(),
    );
    let feeds = ReactionFeeds {
        reduced_motion: true,
        ..pointer_at(CENTER)
    };
    for frame in 0..30_u64 {
        let output = step(&mut executor, frame * 16, &feeds).unwrap();
        // No glyph moves; only colour cues may differ.
        let moved = output
            .cells()
            .iter()
            .zip(base.cells())
            .any(|(a, b)| a.ch != b.ch);
        assert!(!moved, "reduced motion must not displace glyphs");
    }
}

#[test]
fn cost_estimate_counts_worst_case_reaction_state_before_execution() {
    let grid = GridSize::new(240, 68);
    let cells = grid.cell_count();
    let plain = compile_scene(
        Scene {
            scene_version: "1.0".into(),
            seed: 11,
            nodes: vec![source()],
            edges: Vec::new(),
            output: "src".into(),
            controls: Vec::new(),
            program: None,
        },
        &BUDGET,
    )
    .unwrap()
    .estimate(grid)
    .unwrap();
    assert_eq!(plain.reaction_bytes, 0);
    let frame = plain.frame_bytes;

    // Per cell beyond the output frame: reveal mask 2, click scratch frame 12, window wake and
    // force fields 7; plus bounded per-instance records.
    for (node, per_cell, fixed) in [
        (pointer_force(PointerForceMode::Attract), 2, 32),
        (click_ripple(), 12, 8 * 32),
        (window_avoid(), 7, 32 * 32),
    ] {
        let estimate = compile_scene(graph(node), &BUDGET)
            .unwrap()
            .estimate(grid)
            .unwrap();
        assert_eq!(estimate.reaction_bytes, cells * per_cell + fixed);
        assert_eq!(
            estimate.frame_bytes,
            2 * frame + estimate.reaction_bytes,
            "two output frames plus reaction state"
        );
    }

    // A budget that fits the frames but not the reaction state rejects at compile time.
    let window = compile_scene(graph(window_avoid()), &BUDGET)
        .unwrap()
        .estimate(GridSize::new(40, 20))
        .unwrap();
    let program = compile_scene(graph(window_avoid()), &BUDGET).unwrap();
    let exact = Budget::new(window.frame_bytes, 1 << 24, 1 << 24);
    assert!(program.fit(GridSize::new(40, 20), &exact).is_ok());
    let tight = Budget::new(window.frame_bytes - 1, 1 << 24, 1 << 24);
    assert!(program.fit(GridSize::new(40, 20), &tight).is_err());
}
