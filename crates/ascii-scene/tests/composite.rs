//! FX-007: composite blend and glyph rules, fixtures, identity, and bounds.

use ascii_core::{Budget, CancellationToken, Error, GridSize, MalformedReason};
use ascii_package::{CompositeMode, CompositeParams, Scene, SceneEdge, SceneNode, SolidParams};
use ascii_scene::{
    COMPOSITE_PRESETS, COMPOSITE_RESET, CacheContext, CharCell, CharFrame, ExecutionContext,
    NoSources, SceneExecutor, compile_scene, composite_cell, composite_frames, opacity_to_q8,
};

const BASE: CharCell = CharCell {
    ch: 'a',
    fg: [200, 100, 50, 255],
    bg: [10, 20, 30, 255],
};
const OVER: CharCell = CharCell {
    ch: 'b',
    fg: [100, 200, 250, 255],
    bg: [255, 0, 0, 255],
};
const MODES: [CompositeMode; 3] = [
    CompositeMode::Over,
    CompositeMode::Add,
    CompositeMode::Multiply,
];

fn cell(ch: char, fg: [u8; 4], bg: [u8; 4]) -> CharCell {
    CharCell { ch, fg, bg }
}

#[test]
fn reference_values_for_every_mode_at_each_opacity() {
    // (mode, opacity_q8, expected)
    let cases = [
        (CompositeMode::Over, 0, BASE),
        (
            CompositeMode::Over,
            128,
            cell('b', [150, 150, 150, 255], [133, 10, 15, 255]),
        ),
        (CompositeMode::Over, 256, OVER),
        (CompositeMode::Add, 0, BASE),
        (
            CompositeMode::Add,
            128,
            cell('b', [250, 200, 175, 255], [138, 20, 30, 255]),
        ),
        (
            CompositeMode::Add,
            256,
            cell('b', [255, 255, 255, 255], [255, 20, 30, 255]),
        ),
        (CompositeMode::Multiply, 0, BASE),
        (
            CompositeMode::Multiply,
            256,
            cell('a', [78, 78, 49, 255], [10, 0, 0, 255]),
        ),
    ];
    for (mode, opacity, expected) in cases {
        let got = composite_cell(BASE, OVER, mode, opacity);
        assert_eq!(got, expected, "{mode:?}@{opacity}");
    }
}

#[test]
fn multiply_half_opacity_is_between_base_and_full_multiply() {
    let half = composite_cell(BASE, OVER, CompositeMode::Multiply, 128);
    assert_eq!(half.ch, 'a');
    for channel in 0..3 {
        assert!(half.fg[channel] <= BASE.fg[channel]);
        assert!(
            half.fg[channel]
                >= composite_cell(BASE, OVER, CompositeMode::Multiply, 256).fg[channel]
        );
    }
    assert_eq!(half.fg[3], 255);
}

#[test]
fn transparent_endpoints_are_identity_or_adopt_the_other_side() {
    for mode in MODES {
        for opacity in [0, 128, 256] {
            assert_eq!(composite_cell(BASE, CharCell::BLANK, mode, opacity), BASE);
        }
    }
    assert_eq!(
        composite_cell(CharCell::BLANK, OVER, CompositeMode::Over, 256),
        OVER
    );
    assert_eq!(
        composite_cell(CharCell::BLANK, OVER, CompositeMode::Add, 256),
        OVER
    );
    // Multiply is color-only: a transparent base stays transparent.
    assert_eq!(
        composite_cell(CharCell::BLANK, OVER, CompositeMode::Multiply, 256),
        CharCell::BLANK
    );
}

#[test]
fn faint_overlay_glyph_does_not_replace_the_base_glyph() {
    let faint = cell('z', [255, 255, 255, 100], [0; 4]);
    let out = composite_cell(BASE, faint, CompositeMode::Over, 256);
    assert_eq!(out.ch, 'a');
    assert_eq!(out.fg, BASE.fg);
    // Opacity scales coverage: an opaque overlay at 0.25 does not select its glyph.
    assert_eq!(composite_cell(BASE, OVER, CompositeMode::Over, 64).ch, 'a');
    assert_eq!(composite_cell(BASE, OVER, CompositeMode::Over, 128).ch, 'b');
}

#[test]
fn swapping_base_and_overlay_changes_the_over_result() {
    let ab = composite_cell(BASE, OVER, CompositeMode::Over, 256);
    let ba = composite_cell(OVER, BASE, CompositeMode::Over, 256);
    assert_ne!(ab, ba);
    assert_eq!((ab.ch, ba.ch), ('b', 'a'));
}

fn frame(grid: GridSize, seed: u64) -> CharFrame {
    let mut state = seed | 1;
    let cells = (0..grid.cell_count())
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let bits = (state >> 24) as u32;
            let byte = |shift: u32| ((bits >> shift) & 0xff) as u8;
            let ch = if bits.is_multiple_of(5) {
                ' '
            } else {
                char::from(b'a' + (bits % 26) as u8)
            };
            cell(
                ch,
                [byte(0), byte(8), byte(16), byte(4) | 0x80],
                [byte(2), byte(10), byte(18), byte(6)],
            )
        })
        .collect();
    CharFrame::try_new(grid, cells).unwrap()
}

#[test]
fn mismatched_grids_are_a_typed_error() {
    let a = frame(GridSize::new(4, 4), 1);
    let b = frame(GridSize::new(4, 5), 2);
    assert_eq!(
        composite_frames(&a, &b, CompositeMode::Over, 256).unwrap_err(),
        Error::Malformed(MalformedReason::InvalidConfiguration)
    );
}

#[test]
fn zero_opacity_is_identity_for_all_modes_and_frames() {
    let a = frame(GridSize::new(4, 4), 3);
    let b = frame(GridSize::new(4, 4), 4);
    for mode in MODES {
        assert_eq!(composite_frames(&a, &b, mode, 0).unwrap(), a);
        let blank = CharFrame::try_new(a.grid(), vec![CharCell::BLANK; 16]).unwrap();
        assert_eq!(composite_frames(&a, &blank, mode, 256).unwrap(), a);
    }
}

#[test]
fn outputs_always_keep_premultiplied_invariants_and_valid_glyphs() {
    let grid = GridSize::new(4, 4);
    let a = frame(grid, 11);
    let b = frame(grid, 12);
    for mode in MODES {
        for opacity in [0, 1, 64, 128, 255, 256] {
            let out = composite_frames(&a, &b, mode, opacity).unwrap();
            // Validates every scalar against the single-cell contract and the cell count.
            CharFrame::try_new(out.grid(), out.cells().to_vec()).unwrap();
            for (cell, (base, over)) in out.cells().iter().zip(a.cells().iter().zip(b.cells())) {
                assert!(
                    cell.ch == base.ch || cell.ch == over.ch,
                    "no foreign glyphs"
                );
            }
        }
    }
}

#[test]
fn parameters_are_validated_before_use() {
    for bad in [f64::NAN, f64::INFINITY, -0.1, 1.0001] {
        assert!(opacity_to_q8(bad).is_err(), "{bad}");
    }
    assert_eq!(opacity_to_q8(0.0).unwrap(), 0);
    assert_eq!(opacity_to_q8(0.5).unwrap(), 128);
    assert_eq!(opacity_to_q8(1.0).unwrap(), 256);
}

#[test]
fn presets_are_the_documented_safe_set() {
    let summary: Vec<_> = COMPOSITE_PRESETS
        .iter()
        .map(|p| (p.id, p.mode, p.opacity))
        .collect();
    assert_eq!(
        summary,
        [
            ("over", CompositeMode::Over, 1.0),
            ("subtle-add", CompositeMode::Add, 0.2),
            ("multiply", CompositeMode::Multiply, 0.5),
        ]
    );
    assert_eq!(COMPOSITE_RESET.id, "over");
    assert!(
        COMPOSITE_PRESETS
            .iter()
            .all(|p| !p.tooltip.is_empty() && opacity_to_q8(p.opacity).is_ok())
    );
}

fn solid(id: &str, color: &str) -> SceneNode {
    SceneNode::Solid {
        id: id.into(),
        params: SolidParams {
            color: color.into(),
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
fn comp_scene(mode: CompositeMode, opacity: f64, edges: Vec<SceneEdge>) -> Scene {
    Scene {
        scene_version: "1.0".into(),
        seed: 7,
        controls: Vec::new(),
        program: None,
        nodes: vec![
            solid("a", "#ff000080"),
            solid("b", "#0000ffff"),
            SceneNode::Composite {
                id: "c".into(),
                params: CompositeParams { mode, opacity },
            },
        ],
        edges,
        output: "c".into(),
    }
}

const BUDGET: Budget = Budget::new(1 << 24, 1 << 24, 1 << 24);

fn run(scene: Scene) -> CharFrame {
    let program = compile_scene(scene, &BUDGET).unwrap();
    let cancel = CancellationToken::new();
    SceneExecutor::new(program)
        .execute(
            &ExecutionContext {
                cache: CacheContext {
                    grid: GridSize::new(4, 4),
                    source_generation: 1,
                    font_fingerprint: 9,
                    timeline_epoch: 0,
                },
                time_millis: 0,
                budget: &BUDGET,
                cancellation: &cancel,
            },
            &mut NoSources,
        )
        .unwrap()
}

#[test]
fn graph_execution_respects_slot_order_and_rejects_bad_slots() {
    let forward = run(comp_scene(
        CompositeMode::Over,
        1.0,
        vec![edge("a", "c", 0), edge("b", "c", 1)],
    ));
    let swapped = run(comp_scene(
        CompositeMode::Over,
        1.0,
        vec![edge("b", "c", 0), edge("a", "c", 1)],
    ));
    assert_ne!(forward, swapped);
    // Opaque blue over translucent red is blue; the reverse mixes in red.
    assert_eq!(forward.cells()[0].bg, [0, 0, 255, 255]);
    assert_eq!(swapped.cells()[0].bg[3], 255);
    assert_ne!(swapped.cells()[0].bg, [0, 0, 255, 255]);

    for edges in [
        vec![edge("a", "c", 0), edge("b", "c", 0)],
        vec![edge("a", "c", 0)],
        vec![edge("a", "c", 1)],
    ] {
        assert!(compile_scene(comp_scene(CompositeMode::Over, 1.0, edges), &BUDGET).is_err());
    }
}

#[test]
fn graph_rejects_out_of_range_opacity_and_creates_no_history() {
    let edges = vec![edge("a", "c", 0), edge("b", "c", 1)];
    for bad in [f64::NAN, -1.0, 2.0] {
        assert!(
            compile_scene(comp_scene(CompositeMode::Add, bad, edges.clone()), &BUDGET).is_err()
        );
    }
    let program = compile_scene(comp_scene(CompositeMode::Add, 0.0, edges), &BUDGET).unwrap();
    let cost = program.estimate(GridSize::new(240, 68)).unwrap();
    assert_eq!(cost.history_frames, 0);
}

#[test]
fn wallpaper_sized_run_is_reproducible_for_600_steps() {
    let grid = GridSize::new(240, 68);
    let digest = |mode: CompositeMode| {
        let mut base = frame(grid, 7);
        let mut hash = 0_u64;
        for step in 0..600_u64 {
            let overlay = frame(grid, step + 100);
            base = composite_frames(&base, &overlay, mode, 51).unwrap();
            assert_eq!(base.grid(), grid);
            hash = hash.rotate_left(5) ^ base.content_hash();
        }
        hash
    };
    for mode in MODES {
        assert_eq!(digest(mode), digest(mode), "{mode:?} must be reproducible");
    }
}
