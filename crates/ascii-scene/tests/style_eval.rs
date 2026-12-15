//! Style evaluation on the MON-004 responsive layout layer (SDK-003).
//!
//! The style tables below are scene 1.4 data, exactly what `ascii-author` emits and a package
//! carries; they go through the canonical decoder before the evaluator sees them. Expected cell
//! boxes are hand-computed with exact rationals: positions round half to even, sizes floor.

use ascii_program::decode_sections;
use ascii_program::fixed::ONE;
use ascii_program::style::StyleTables;
use ascii_program::{Ident, ParamDecl};
use ascii_scene::style::{CellBox, ParamValue, StyleEngine, StyleEnv, StyleError, StyleTree};
use ascii_scene::{
    ContrastPreference, FitPolicy, MediaPreferences, SceneDimensions, SceneViewport,
    ViewportMetrics,
};
use serde_json::{Value, json};

const Q: i64 = 1 << 16;

fn len(value: i64, unit: &str) -> Value {
    json!({"len": value * Q, "unit": unit})
}

/// Decodes the sections; tables the test leaves out are written as the empty arrays the
/// canonical format requires.
fn decode(document: &Value) -> (Vec<ParamDecl>, StyleTables) {
    let mut document = document.clone();
    let style = document["style"].as_object_mut().unwrap();
    for table in [
        "properties",
        "conditions",
        "rules",
        "keyframes",
        "animations",
        "transitions",
    ] {
        style.entry(table).or_insert_with(|| json!([]));
    }
    let program = decode_sections(&document)
        .expect("valid scene 1.4 sections")
        .unwrap();
    (program.params().to_vec(), program.style.unwrap())
}

/// `panel` and `bar` at the top level, `inner` inside `panel`, overlay `hud` with widget
/// `label`.
fn tree() -> StyleTree {
    let mut tree = StyleTree::new();
    let panel = tree.add_layer(id("panel"), None).unwrap();
    tree.add_layer(id("inner"), Some(panel)).unwrap();
    tree.add_layer(id("bar"), None).unwrap();
    let hud = tree.add_layer(id("hud"), None).unwrap();
    tree.add_widget(hud, id("label"), None).unwrap();
    tree
}

const PANEL: usize = 0;
const INNER: usize = 1;
const BAR: usize = 2;
const LABEL: usize = 4;

fn id(text: &str) -> Ident {
    Ident::new(text).unwrap()
}

/// The layout rules of the resolution matrix:
///
/// ```css
/// #panel { left: 12vw; top: 20vh; width: 50vw; height: 10lh; }
/// #panel > #inner { left: 2ch; top: 1rem; width: 50%; height: calc(100% - 2lh); }
/// #bar { right: 0; bottom: 0; width: clamp(20ch, 40vw, 120ch); height: max(2lh, 6vh); }
/// ```
fn layout_document() -> Value {
    json!({
        "style": {
            "rules": [
                {"node": "panel", "decls": [
                    {"prop": "left", "value": len(12, "vw")},
                    {"prop": "top", "value": len(20, "vh")},
                    {"prop": "width", "value": len(50, "vw")},
                    {"prop": "height", "value": len(10, "lh")}
                ]},
                {"node": "inner", "decls": [
                    {"prop": "left", "value": len(2, "ch")},
                    {"prop": "top", "value": len(1, "rem")},
                    {"prop": "width", "value": len(50, "%")},
                    {"prop": "height", "value": {"expr": [len(100, "%"), len(2, "lh"), "sub"]}}
                ]},
                {"node": "bar", "decls": [
                    {"prop": "right", "value": len(0, "px")},
                    {"prop": "bottom", "value": len(0, "px")},
                    {"prop": "width", "value": {"expr": [
                        len(20, "ch"), len(40, "vw"), len(120, "ch"), "clamp"
                    ]}},
                    {"prop": "height", "value": {"expr": [len(2, "lh"), len(6, "vh"), "max"]}}
                ]}
            ]
        }
    })
}

/// A grid of 8x16 DPI-independent pixel cells filling a `width` x `height` output at `scale` %.
fn env(width: u32, height: u32, scale: u16) -> StyleEnv {
    let cell_w = 8 * u32::from(scale) / 100;
    let cell_h = 16 * u32::from(scale) / 100;
    let viewport = SceneViewport::new(width, height)
        .unwrap()
        .with_scale_percent(scale)
        .unwrap();
    let dimensions = SceneDimensions::new(width / cell_w, height / cell_h)
        .unwrap()
        .with_viewport(viewport)
        .unwrap();
    StyleEnv {
        metrics: ViewportMetrics::new(dimensions, (8, 16)),
        preferences: MediaPreferences::default(),
    }
}

fn cells(b: [i64; 4]) -> CellBox {
    CellBox {
        x: b[0],
        y: b[1],
        width: b[2],
        height: b[3],
    }
}

type Case = (u32, u32, u16, (u32, u32), [i64; 4], [i64; 4], [i64; 4]);

/// (width, height, scale %, grid, panel, inner, bar) with boxes as `[x, y, width, height]`.
const MATRIX: &[Case] = &[
    (
        1366,
        768,
        100,
        (170, 48),
        [20, 10, 85, 10],
        [22, 11, 42, 8],
        [102, 45, 68, 2],
    ),
    (
        1366,
        768,
        150,
        (113, 32),
        [14, 6, 56, 10],
        [16, 7, 28, 8],
        [68, 30, 45, 2],
    ),
    (
        1366,
        768,
        200,
        (85, 24),
        [10, 5, 42, 10],
        [12, 6, 21, 8],
        [51, 22, 34, 2],
    ),
    (
        1920,
        1080,
        100,
        (240, 67),
        [29, 13, 120, 10],
        [31, 14, 60, 8],
        [144, 63, 96, 4],
    ),
    (
        1920,
        1080,
        150,
        (160, 45),
        [19, 9, 80, 10],
        [21, 10, 40, 8],
        [96, 42, 64, 2],
    ),
    (
        1920,
        1080,
        200,
        (120, 33),
        [14, 7, 60, 10],
        [16, 8, 30, 8],
        [72, 31, 48, 2],
    ),
    (
        3440,
        1440,
        100,
        (430, 90),
        [52, 18, 215, 10],
        [54, 19, 107, 8],
        [310, 85, 120, 5],
    ),
    (
        3440,
        1440,
        150,
        (286, 60),
        [34, 12, 143, 10],
        [36, 13, 71, 8],
        [172, 56, 114, 3],
    ),
    (
        3440,
        1440,
        200,
        (215, 45),
        [26, 9, 107, 10],
        [28, 10, 53, 8],
        [129, 42, 86, 2],
    ),
    (
        1080,
        1920,
        100,
        (135, 120),
        [16, 24, 67, 10],
        [18, 25, 33, 8],
        [81, 113, 54, 7],
    ),
    (
        1080,
        1920,
        150,
        (90, 80),
        [11, 16, 45, 10],
        [13, 17, 22, 8],
        [54, 75, 36, 4],
    ),
    (
        1080,
        1920,
        200,
        (67, 60),
        [8, 12, 33, 10],
        [10, 13, 16, 8],
        [40, 56, 26, 3],
    ),
    (
        3840,
        2160,
        100,
        (480, 135),
        [58, 27, 240, 10],
        [60, 28, 120, 8],
        [360, 127, 120, 8],
    ),
    (
        3840,
        2160,
        150,
        (320, 90),
        [38, 18, 160, 10],
        [40, 19, 80, 8],
        [200, 85, 120, 5],
    ),
    (
        3840,
        2160,
        200,
        (240, 67),
        [29, 13, 120, 10],
        [31, 14, 60, 8],
        [144, 63, 96, 4],
    ),
];

#[test]
fn layer_boxes_match_hand_computed_cells_across_resolutions_and_scales() {
    let (params, tables) = decode(&layout_document());
    let mut engine = StyleEngine::new(tables, &params, tree()).unwrap();
    for (width, height, scale, grid, panel, inner, bar) in MATRIX {
        let at = env(*width, *height, *scale);
        assert_eq!(
            (at.metrics.columns(), at.metrics.rows()),
            *grid,
            "{width}x{height}@{scale}"
        );
        assert!(engine.relayout(at));
        let label = format!("{width}x{height}@{scale}%");
        assert_eq!(
            engine.computed(PANEL).unwrap().box_cells(),
            cells(*panel),
            "panel {label}"
        );
        assert_eq!(
            engine.computed(INNER).unwrap().box_cells(),
            cells(*inner),
            "inner {label}"
        );
        assert_eq!(
            engine.computed(BAR).unwrap().box_cells(),
            cells(*bar),
            "bar {label}"
        );
        // Widgets without layout rules take their overlay's box (the viewport here).
        assert_eq!(
            engine.computed(LABEL).unwrap().box_cells(),
            cells([0, 0, i64::from(grid.0), i64::from(grid.1)])
        );
    }
}

#[test]
fn exact_cell_multiples_never_lose_a_cell_to_rounding() {
    // `n lh` and `n ch` are exactly n cells even when the pitch (1080 / 67 px) is not a
    // Q16.16 value; flooring must not turn 10 cells into 9.
    let document = json!({"style": {"rules": [
        {"node": "panel", "decls": [
            {"prop": "width", "value": len(37, "ch")},
            {"prop": "height", "value": len(10, "lh")}
        ]},
        {"node": "bar", "decls": [
            {"prop": "width", "value": len(7, "cells")},
            {"prop": "height", "value": len(1, "rem")}
        ]}
    ]}});
    let (params, tables) = decode(&document);
    let mut engine = StyleEngine::new(tables, &params, tree()).unwrap();
    for width in [1000, 1366, 1920, 2560, 3440, 3840] {
        for height in [700, 768, 1080, 1440, 1600, 2160] {
            for scale in [100, 125, 150, 175, 200, 300, 500] {
                if u32::from(scale) * 16 / 100 > height / 12
                    || u32::from(scale) * 8 / 100 > width / 40
                {
                    continue;
                }
                engine.relayout(env(width, height, scale));
                let panel = engine.computed(PANEL).unwrap().box_cells();
                let bar = engine.computed(BAR).unwrap().box_cells();
                let at = format!("{width}x{height}@{scale}");
                assert_eq!((panel.width, panel.height), (37, 10), "{at}");
                assert_eq!((bar.width, bar.height), (7, 1), "{at}");
            }
        }
    }
}

#[test]
fn aspect_and_scale_extremes_stay_cell_exact() {
    let (params, tables) = decode(&layout_document());
    let mut engine = StyleEngine::new(tables, &params, tree()).unwrap();
    // 32:9 at 100%: 640 x 90 cells.
    engine.relayout(env(5120, 1440, 100));
    assert_eq!(
        engine.computed(PANEL).unwrap().box_cells(),
        cells([77, 18, 320, 10])
    );
    // 500% scale on 4K: 40 x 80 px cells, a 96 x 27 grid.
    engine.relayout(env(3840, 2160, 500));
    assert_eq!(
        engine.computed(PANEL).unwrap().box_cells(),
        cells([12, 5, 48, 10])
    );
    assert_eq!(
        engine.computed(BAR).unwrap().box_cells(),
        // clamp(20ch, 38.4 cells, 120ch) = 38.4 cells; max(2lh, 1.62 rows) = 2 rows.
        cells([58, 25, 38, 2])
    );
    // A one-cell grid: positive sizes keep at least one cell.
    let viewport = SceneViewport::new(8, 16).unwrap();
    let dimensions = SceneDimensions::new(1, 1)
        .unwrap()
        .with_viewport(viewport)
        .unwrap();
    engine.relayout(StyleEnv {
        metrics: ViewportMetrics::new(dimensions, (8, 16)),
        preferences: MediaPreferences::default(),
    });
    let panel = engine.computed(PANEL).unwrap().box_cells();
    assert_eq!((panel.width, panel.height), (1, 10));
    // Zero-size viewports never reach the evaluator.
    assert!(SceneViewport::new(0, 1080).is_none());
    assert!(SceneViewport::new(1920, 0).is_none());
}

/// Conditions: 0 `(min-width: 1200px)`, 1 `(orientation: portrait)`,
/// 2 `(min-resolution: 1.5dppx)`, 3 `(prefers-reduced-motion: reduce)`,
/// 4 `(prefers-contrast: more)`, 5 `@container panel (width > 40 cells)`,
/// 6 `not (min-width: 1200px)`, 7 `(aspect-ratio >= 2)`.
fn breakpoint_document() -> Value {
    json!({
        "params": [
            {"id": "glow", "type": "number", "default": 0, "min": 0, "max": 65536, "label": "Glow"}
        ],
        "style": {
            "conditions": [
                {"feature": "width", "cmp": "ge", "value": len(1200, "px")},
                {"feature": "orientation", "cmp": "eq", "value": {"kw": "portrait"}},
                {"feature": "resolution", "cmp": "ge", "value": {"num": 98304}},
                {"feature": "prefers-reduced-motion", "cmp": "eq", "value": {"kw": "reduce"}},
                {"feature": "prefers-contrast", "cmp": "eq", "value": {"kw": "more"}},
                {"container": {"node": "panel"}, "feature": "width", "cmp": "gt",
                 "value": len(40, "cells")},
                {"not": 0},
                {"feature": "aspect-ratio", "cmp": "ge", "value": {"num": 131072}}
            ],
            "rules": [
                {"node": "panel", "decls": [{"prop": "width", "value": len(50, "vw")}]},
                {"node": "panel", "when": 0, "decls": [{"prop": "z-index", "value": {"int": 1}}]},
                {"node": "panel", "when": 1, "decls": [{"prop": "z-index", "value": {"int": 2}}]},
                {"node": "panel", "when": 2, "decls": [{"prop": "opacity", "value": {"num": 32768}}]},
                {"node": "panel", "when": 3, "decls": [{"prop": "visibility", "value": {"kw": "hidden"}}]},
                {"when": 4, "decls": [{"prop": "color", "value": {"color": "#ffffffff"}}]},
                {"node": "inner", "when": 5, "decls": [{"prop": "z-index", "value": {"int": 5}}]},
                {"node": "bar", "when": 6, "decls": [{"prop": "display", "value": {"kw": "none"}}]},
                {"node": "bar", "when": 7, "decls": [{"prop": "opacity", "value": {"param": "glow"}}]}
            ]
        }
    })
}

#[test]
fn crossing_a_breakpoint_flips_exactly_the_expected_rules() {
    let (params, tables) = decode(&breakpoint_document());
    let mut engine = StyleEngine::new(tables, &params, tree()).unwrap();

    // Landscape 1920x1080 at 100%: min-width holds; the panel is 120 cells (> 40).
    engine.relayout(env(1920, 1080, 100));
    assert_eq!(engine.active_rules(), vec![0, 1, 6]);
    assert_eq!(engine.computed(PANEL).unwrap().z_index(), Some(1));
    assert_eq!(engine.computed(INNER).unwrap().z_index(), Some(5));
    assert!(engine.computed(BAR).unwrap().rendered());

    // Rotation to portrait 1080x1920: min-width fails, portrait holds, the panel is 67 cells.
    engine.relayout(env(1080, 1920, 100));
    assert_eq!(engine.active_rules(), vec![0, 2, 6, 7]);
    assert_eq!(engine.computed(PANEL).unwrap().z_index(), Some(2));
    assert!(!engine.computed(BAR).unwrap().rendered(), "display: none");

    // A small portrait output: the container query on #panel stops matching (33 cells).
    engine.relayout(env(540, 960, 100));
    assert_eq!(engine.active_rules(), vec![0, 2, 7]);
    assert_eq!(engine.computed(INNER).unwrap().z_index(), None);

    // DPI change alone (same pixels): min-resolution 1.5dppx starts to hold.
    engine.relayout(env(1920, 1080, 150));
    assert_eq!(engine.active_rules(), vec![0, 1, 3, 6]);
    assert_eq!(engine.computed(PANEL).unwrap().opacity(), ONE / 2);

    // Motion and contrast settings are re-layouts too.
    let mut at = env(1920, 1080, 150);
    at.preferences = MediaPreferences {
        reduced_motion: true,
        contrast: ContrastPreference::More,
    };
    engine.relayout(at);
    assert_eq!(engine.active_rules(), vec![0, 1, 3, 4, 5, 6]);
    assert!(!engine.computed(PANEL).unwrap().visible());
    assert_eq!(engine.root().color(), [255, 255, 255, 255]);

    // 32:9: aspect-ratio >= 2 holds; the bar's opacity follows the `glow` parameter.
    engine.relayout(env(5120, 1440, 100));
    assert_eq!(engine.active_rules(), vec![0, 1, 6, 8]);
    assert_eq!(engine.computed(BAR).unwrap().opacity(), 0);
    engine
        .set_param(&id("glow"), ParamValue::Number(ONE / 4))
        .unwrap();
    engine.relayout(env(5120, 1440, 100));
    assert_eq!(engine.computed(BAR).unwrap().opacity(), ONE / 4);
}

#[test]
fn unchanged_relayouts_and_frames_do_no_style_work() {
    let (params, tables) = decode(&breakpoint_document());
    let mut engine = StyleEngine::new(tables, &params, tree()).unwrap();
    let at = env(1920, 1080, 100);
    assert!(engine.relayout(at));
    let after_first = engine.stats();
    assert_eq!(after_first.recomputes, 1);
    assert!(after_first.condition_evaluations > 0);
    // A thousand frames that re-announce the same layout: no recompute, no condition work.
    for _ in 0..1_000 {
        assert!(!engine.relayout(at));
    }
    let after_frames = engine.stats();
    assert_eq!(after_frames.recomputes, 1);
    assert_eq!(after_frames.relayouts, 1_001);
    assert_eq!(
        after_frames.condition_evaluations,
        after_first.condition_evaluations
    );
    assert_eq!(
        after_frames.rule_applications,
        after_first.rule_applications
    );
    // The next real change recomputes exactly once.
    assert!(engine.relayout(env(1080, 1920, 100)));
    assert!(!engine.relayout(env(1080, 1920, 100)));
    assert_eq!(engine.stats().recomputes, 2);
}

#[test]
fn object_fit_maps_onto_the_mon_004_fit_policies() {
    let document = json!({"style": {"rules": [
        {"node": "panel", "decls": [{"prop": "object-fit", "value": {"kw": "cover"}}]},
        {"node": "inner", "decls": [
            {"prop": "object-fit", "value": {"kw": "contain"}},
            {"prop": "overflow", "value": {"kw": "hidden"}}
        ]},
        {"node": "bar", "decls": [
            {"prop": "object-fit", "value": {"kw": "contain"}},
            {"prop": "overflow", "value": {"kw": "visible"}}
        ]},
        {"node": "hud", "decls": [{"prop": "object-fit", "value": {"kw": "scale-down"}}]}
    ]}});
    let (params, tables) = decode(&document);
    let mut engine = StyleEngine::new(tables, &params, tree()).unwrap();
    engine.relayout(env(1920, 1080, 100));
    let fit = |element| engine.computed(element).unwrap().fit();
    assert_eq!(fit(PANEL), FitPolicy::Cover);
    assert_eq!(fit(INNER), FitPolicy::Contain);
    assert_eq!(fit(BAR), FitPolicy::FillSubjectCentred);
    assert_eq!(fit(3), FitPolicy::ScaleDown);
}

#[test]
fn binding_errors_are_typed() {
    let unknown = json!({"style": {"rules": [
        {"node": "missing", "decls": [{"prop": "opacity", "value": {"num": 0}}]}
    ]}});
    let (params, tables) = decode(&unknown);
    assert_eq!(
        StyleEngine::new(tables, &params, tree()).unwrap_err(),
        StyleError::UnknownTarget { rule: 0 }
    );
    // A container query naming a layer that is not an ancestor of the rule's target.
    let stray = json!({"style": {
        "conditions": [{"container": {"node": "bar"}, "feature": "width", "cmp": "gt",
                        "value": len(1, "cells")}],
        "rules": [{"node": "inner", "when": 0, "decls": [{"prop": "opacity", "value": {"num": 0}}]}]
    }});
    let (params, tables) = decode(&stray);
    assert!(matches!(
        StyleEngine::new(tables, &params, tree()),
        Err(StyleError::ContainerNotAncestor { rule: 0, .. })
    ));
}
