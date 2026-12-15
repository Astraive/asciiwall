//! CSS motion on the fixed-step scene timeline (SDK-004): exact keyframe samples with every
//! fill mode and direction, easing, transitions, animated custom properties, reduced motion,
//! static detection, transforms painted by inverse cell sampling, and export determinism.
//!
//! The style tables are scene 1.4 data, exactly what `ascii-author` emits; they go through the
//! canonical decoder before the engine sees them. Expected values are hand-computed in Q16.16.
//! Transform goldens live in `tests/goldens/style_animation.txt`; `UPDATE_GOLDENS=1` rewrites
//! them.

use std::collections::BTreeMap;

use ascii_core::GridSize;
use ascii_package::CompositeMode;
use ascii_program::decode_sections;
use ascii_program::fixed::ONE;
use ascii_program::style::StyleTables;
use ascii_program::{Ident, ParamDecl};
use ascii_scene::style::{
    CellBox, Offset, Paint, ParamValue, SceneTime, StyleEngine, StyleEnv, StyleError, StyleTree,
    TransformFn, paint,
};
use ascii_scene::{
    CharCell, CharFrame, MediaPreferences, SceneDimensions, SceneViewport, ViewportMetrics,
};
use serde_json::{Value, json};

#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

const Q: i64 = 1 << 16;
const GOLDENS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/goldens/style_animation.txt"
);

fn id(text: &str) -> Ident {
    Ident::new(text).unwrap()
}

fn num(value: i64) -> Value {
    json!({ "num": value })
}

fn len(value: i64, unit: &str) -> Value {
    json!({"len": value * Q, "unit": unit})
}

fn kw(word: &str) -> Value {
    json!({ "kw": word })
}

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

/// Layers `field`, `dust`, `sky` and `veil`.
fn tree() -> StyleTree {
    let mut tree = StyleTree::new();
    for name in ["field", "dust", "sky", "veil"] {
        tree.add_layer(id(name), None).unwrap();
    }
    tree
}

const FIELD: usize = 0;
const DUST: usize = 1;
const SKY: usize = 2;
const VEIL: usize = 3;

fn env_with(width: u32, height: u32, reduced_motion: bool) -> StyleEnv {
    let viewport = SceneViewport::new(width, height).unwrap();
    let dimensions = SceneDimensions::new(width / 8, height / 16)
        .unwrap()
        .with_viewport(viewport)
        .unwrap();
    StyleEnv {
        metrics: ViewportMetrics::new(dimensions, (8, 16)),
        preferences: MediaPreferences {
            reduced_motion,
            ..MediaPreferences::default()
        },
    }
}

fn env() -> StyleEnv {
    env_with(640, 320, false)
}

fn animation(
    duration: i64,
    delay: i64,
    iterations: Value,
    direction: &str,
    fill: &str,
    easing: Value,
) -> Value {
    json!({
        "keyframes": 0,
        "duration_ms": duration,
        "delay_ms": delay,
        "iterations": iterations,
        "direction": direction,
        "fill_mode": fill,
        "play_state": "running",
        "easing": easing,
    })
}

/// `@keyframes fade { from { opacity: 0 } to { opacity: 1 } }` on four layers whose base
/// opacity is 0.25:
///
/// ```css
/// #field { animation: fade 1s linear 0.5s 2 alternate-reverse both; }
/// #dust  { animation: fade 1s linear 1.5 reverse forwards; }
/// #sky   { animation: fade 1s steps(4, jump-end) 0.5s; }
/// #veil  { animation: fade 1s ease infinite; }
/// ```
fn timing_document() -> Value {
    let base = |node: &str, anim: u16| {
        json!({"node": node, "decls": [
            {"prop": "opacity", "value": num(Q / 4)},
            {"prop": "animation", "value": {"anims": [anim]}}
        ]})
    };
    json!({"style": {
        "keyframes": [{"name": "fade", "stops": [
            {"at": 0, "decls": [{"prop": "opacity", "value": num(0)}]},
            {"at": Q, "decls": [{"prop": "opacity", "value": num(Q)}]}
        ]}],
        "animations": [
            animation(1_000, 500, json!(2 * Q), "alternate-reverse", "both", kw("linear")),
            animation(1_000, 0, json!(3 * Q / 2), "reverse", "forwards", kw("linear")),
            animation(1_000, 500, json!(Q), "normal", "none",
                json!({"call": "steps", "args": [{"int": 4}, kw("jump-end")]})),
            animation(1_000, 0, json!("infinite"), "normal", "none", kw("ease"))
        ],
        "rules": [base("field", 0), base("dust", 1), base("sky", 2), base("veil", 3)]
    }})
}

fn engine_for(document: &Value) -> StyleEngine {
    let (params, tables) = decode(document);
    StyleEngine::new(tables, &params, tree()).unwrap()
}

fn opacity(engine: &StyleEngine, element: usize) -> i32 {
    engine.computed(element).unwrap().opacity()
}

fn at(engine: &mut StyleEngine, step: u64) {
    engine.advance(SceneTime::new(step, 60));
}

#[test]
fn keyframes_sample_exactly_with_every_fill_mode_and_direction() {
    let mut engine = engine_for(&timing_document());
    assert!(engine.relayout(env()));
    assert!(!engine.is_static());
    // Step 0 (t = 0): #field fills backwards with its first (reversed) iteration at 100%;
    // #sky is in its delay without a backwards fill and shows its base value.
    assert_eq!(opacity(&engine, FIELD), ONE);
    assert_eq!(opacity(&engine, DUST), ONE, "reverse starts at 100%");
    assert_eq!(opacity(&engine, SKY), ONE / 4);
    assert_eq!(opacity(&engine, VEIL), 0);
    let table: &[(u64, [i32; 3])] = &[
        // 500 ms: #field starts iteration 0 reversed; #dust at 50% reversed; #sky at 0%.
        (30, [ONE, ONE / 2, 0]),
        // 650 ms: #field at 15% reversed; #dust at 35% reversed; steps(4) of 15% is 0.
        (39, [ONE * 85 / 100 + 1, ONE * 35 / 100 + 1, 0]),
        // 750 ms: 25% reversed is 75%; #sky at 25% -> one step.
        (45, [ONE * 3 / 4, ONE / 4, ONE / 4]),
        // 1000 ms: #field at 50%; #dust finishes iteration 0 and starts 1 at 100% (reversed);
        // #sky at 50%.
        (60, [ONE / 2, ONE, ONE / 2]),
        // 1250 ms: #field in iteration 1 (forwards) at 25%; #dust at 75% of iteration 1
        // reversed; #sky at 75%.
        (75, [ONE / 4, ONE * 3 / 4, ONE * 3 / 4]),
        // 1500 ms: #field starts iteration 1 (forwards) at 0%; #dust ended at 1.5 iterations
        // (50% reversed) and holds it forwards; #sky ended and, without a forwards fill,
        // returns to its base value.
        (90, [0, ONE / 2, ONE / 4]),
        // 2500 ms: #field ended after two iterations, the last forwards, holding 100% (both).
        (150, [ONE, ONE / 2, ONE / 4]),
        (600, [ONE, ONE / 2, ONE / 4]),
    ];
    for (step, expected) in table {
        at(&mut engine, *step);
        let got = [
            opacity(&engine, FIELD),
            opacity(&engine, DUST),
            opacity(&engine, SKY),
        ];
        // Q16.16 sampling of 15%, 35% and 85% rounds half to even at the last bit.
        for (got, want) in got.iter().zip(expected) {
            assert!(
                (got - want).abs() <= 1,
                "step {step}: {got:?} != {expected:?}"
            );
        }
    }
}

#[test]
fn css_ease_matches_the_reference_curve() {
    let mut engine = engine_for(&timing_document());
    engine.relayout(env());
    // `ease` = cubic-bezier(0.25, 0.1, 0.25, 1) at x = 0.5 is y = 0.8024033877399112.
    at(&mut engine, 30);
    assert!((i64::from(opacity(&engine, VEIL)) - 52_586).abs() <= 2);
    // x = 0.25 -> y = 0.40851059...; x = 0.75 -> y = 0.96045523...
    at(&mut engine, 15);
    assert!((i64::from(opacity(&engine, VEIL)) - 26_772).abs() <= 2);
    at(&mut engine, 45);
    assert!((i64::from(opacity(&engine, VEIL)) - 62_945).abs() <= 2);
    // The infinite animation repeats exactly: step 30 + 60k samples the same value.
    at(&mut engine, 90);
    let repeat = opacity(&engine, VEIL);
    at(&mut engine, 30 + 60 * 1_000);
    assert_eq!(opacity(&engine, VEIL), repeat);
    assert!(!engine.is_static());
}

#[test]
fn finite_animations_report_static_after_they_end() {
    let mut document = timing_document();
    // Drop the infinite #veil animation.
    document["style"]["rules"]
        .as_array_mut()
        .unwrap()
        .truncate(3);
    document["style"]["animations"]
        .as_array_mut()
        .unwrap()
        .truncate(3);
    let mut engine = engine_for(&document);
    engine.relayout(env());
    engine.take_output_dirty();
    assert!(!engine.is_static());
    at(&mut engine, 149);
    assert!(!engine.is_static());
    assert!(engine.take_output_dirty());
    at(&mut engine, 150);
    assert!(engine.is_static(), "every animation has ended");
    assert!(engine.take_output_dirty());
    let recomputes = engine.stats().timeline_recomputes;
    for step in 151..300 {
        at(&mut engine, step);
        assert!(!engine.take_output_dirty());
    }
    assert_eq!(
        engine.stats().timeline_recomputes,
        recomputes,
        "no work once static"
    );
}

#[test]
fn reduced_motion_freezes_animations_and_completes_transitions() {
    let mut engine = engine_for(&timing_document());
    engine.relayout(env_with(640, 320, true));
    assert!(engine.is_static(), "reduced motion runs no timeline");
    // Finite with a forwards fill: the end state. Without one: the base value. Infinite: the
    // start of its first iteration.
    assert_eq!(opacity(&engine, FIELD), ONE);
    assert_eq!(opacity(&engine, DUST), ONE / 2);
    assert_eq!(opacity(&engine, SKY), ONE / 4);
    assert_eq!(opacity(&engine, VEIL), 0);
    for step in [1, 30, 600] {
        at(&mut engine, step);
        assert_eq!(opacity(&engine, FIELD), ONE);
        assert_eq!(opacity(&engine, VEIL), 0);
    }
}

/// `#field { opacity: var(--param-fade); transition: opacity 1s linear; }`.
fn transition_document() -> Value {
    json!({
        "params": [{"id": "fade", "type": "number", "default": Q / 4, "min": 0, "max": Q,
                    "label": "Fade"}],
        "style": {
            "transitions": [{"prop": "opacity", "duration_ms": 1_000, "delay_ms": 0,
                             "easing": kw("linear")}],
            "rules": [{"node": "field", "decls": [
                {"prop": "opacity", "value": {"param": "fade"}},
                {"prop": "transition", "value": {"transitions": [0]}}
            ]}]
        }
    })
}

#[test]
fn transitions_start_on_style_changes_and_retarget_from_the_current_value() {
    let mut engine = engine_for(&transition_document());
    engine.relayout(env());
    assert!(engine.is_static());
    assert_eq!(opacity(&engine, FIELD), ONE / 4);
    at(&mut engine, 30);
    engine
        .set_param(&id("fade"), ParamValue::Number(3 * ONE / 4))
        .unwrap();
    assert!(engine.relayout(env()));
    assert_eq!(engine.stats().transitions_started, 1);
    assert!(!engine.is_static());
    assert_eq!(opacity(&engine, FIELD), ONE / 4, "starts at the old value");
    at(&mut engine, 45);
    assert_eq!(opacity(&engine, FIELD), 3 * ONE / 8);
    // Retarget halfway: a new transition from the current value (0.375) back to 0.25.
    engine
        .set_param(&id("fade"), ParamValue::Number(ONE / 4))
        .unwrap();
    engine.relayout(env());
    at(&mut engine, 60);
    // 0.375 + (0.25 - 0.375) * 0.25 = 0.34375
    assert_eq!(opacity(&engine, FIELD), 11 * ONE / 32);
    at(&mut engine, 105);
    assert_eq!(opacity(&engine, FIELD), ONE / 4);
    assert!(engine.is_static());
    // Under reduced motion a change applies at once.
    engine
        .set_param(&id("fade"), ParamValue::Number(ONE))
        .unwrap();
    engine.relayout(env_with(640, 320, true));
    assert_eq!(opacity(&engine, FIELD), ONE);
    assert!(engine.is_static());
}

#[test]
fn animated_custom_properties_flow_through_var() {
    // @property --warp { syntax: "<number>"; inherits: false; initial-value: 0 }
    // @keyframes warp { to { --warp: 1 } }
    // #field { opacity: calc(var(--warp) / 2); animation: warp 1s linear forwards; }
    let document = json!({"style": {
        "properties": [{"name": "--warp", "syntax": "number", "inherits": false,
                        "initial": num(0)}],
        "keyframes": [{"name": "warp", "stops": [
            {"at": Q, "decls": [{"prop": "--warp", "value": num(Q)}]}
        ]}],
        "animations": [animation(1_000, 0, json!(Q), "normal", "forwards", kw("linear"))],
        "rules": [{"node": "field", "decls": [
            {"prop": "opacity", "value": {"expr": [{"var": "--warp"}, num(2 * Q), "div"]}},
            {"prop": "animation", "value": {"anims": [0]}}
        ]}]
    }});
    let mut engine = engine_for(&document);
    engine.relayout(env());
    assert_eq!(opacity(&engine, FIELD), 0);
    at(&mut engine, 30);
    assert_eq!(opacity(&engine, FIELD), ONE / 4);
    at(&mut engine, 60);
    assert_eq!(opacity(&engine, FIELD), ONE / 2);
    assert!(engine.is_static());
}

#[test]
fn transform_and_keyframe_interpolation() {
    // @keyframes spin { from { transform: rotate(0deg) scale(1) } to { transform: rotate(90deg) } }
    let document = json!({"style": {
        "keyframes": [{"name": "spin", "stops": [
            {"at": 0, "decls": [{"prop": "transform", "value": {"calls": [
                {"call": "rotate", "args": [{"angle": 0}]},
                {"call": "scale", "args": [num(Q), num(Q)]}
            ]}}]},
            {"at": Q, "decls": [{"prop": "transform", "value":
                {"call": "rotate", "args": [{"angle": 90 * Q}]}}]}
        ]}],
        "animations": [animation(1_000, 0, json!(Q), "normal", "both", kw("linear"))],
        "rules": [{"node": "field", "decls": [
            {"prop": "transform", "value": {"call": "translate",
                "args": [len(50, "%"), len(0, "px")]}},
            {"prop": "animation", "value": {"anims": [0]}}
        ]}]
    }});
    let mut engine = engine_for(&document);
    engine.relayout(env());
    at(&mut engine, 30);
    let style = engine.computed(FIELD).unwrap();
    // Lists of matching functions interpolate function by function; the shorter list pads
    // with identity functions.
    assert_eq!(
        style.transform(),
        &[
            TransformFn::Rotate(45 * ONE),
            TransformFn::Scale { x: ONE, y: ONE }
        ]
    );
    at(&mut engine, 60);
    assert_eq!(
        engine.computed(FIELD).unwrap().transform(),
        &[
            TransformFn::Rotate(90 * ONE),
            TransformFn::Scale { x: ONE, y: ONE }
        ]
    );
}

#[test]
fn engine_rejects_tables_over_the_binding_limit() {
    let (params, mut tables) = decode(&timing_document());
    // Clone animations past 64 bindings (one property each) without the decoder.
    let template = tables.animations[0].clone();
    for delay in 0..61 {
        let mut copy = template.clone();
        copy.delay_ms = delay;
        tables.animations.push(copy);
    }
    assert_eq!(tables.animated_bindings(), 65);
    assert!(matches!(
        StyleEngine::new(tables, &params, tree()),
        Err(StyleError::TooManyAnimatedBindings)
    ));
}

// --- transforms painted by inverse cell sampling ----------------------------------------------

fn metrics(width: u32, height: u32) -> ViewportMetrics {
    env_with(width, height, false).metrics
}

/// A box-sized frame of distinct letters: row `r`, column `c` holds `a + (r * w + c) % 26`.
fn letters(width: i64, height: i64) -> CharFrame {
    let cells = (0..height * width)
        .map(|i| CharCell {
            ch: char::from(b'a' + u8::try_from(i % 26).unwrap()),
            fg: [255, 255, 255, 255],
            bg: [0, 0, 0, 0],
        })
        .collect();
    CharFrame::try_new(
        GridSize::new(
            u32::try_from(width).unwrap(),
            u32::try_from(height).unwrap(),
        ),
        cells,
    )
    .unwrap()
}

fn blank(metrics: ViewportMetrics) -> CharFrame {
    CharFrame::try_new(
        GridSize::new(metrics.columns(), metrics.rows()),
        vec![CharCell::BLANK; (metrics.columns() * metrics.rows()) as usize],
    )
    .unwrap()
}

fn text(frame: &CharFrame) -> String {
    let columns = frame.grid().columns() as usize;
    frame
        .cells()
        .chunks(columns)
        .map(|row| {
            row.iter()
                .map(|c| c.ch)
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_owned()
}

/// The painted cells' bounding box in physical pixels (width, height).
fn painted_extent_px(frame: &CharFrame, metrics: ViewportMetrics) -> (i64, i64) {
    let columns = i64::from(frame.grid().columns());
    let (mut x0, mut y0, mut x1, mut y1) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
    for (i, cell) in frame.cells().iter().enumerate() {
        if cell.ch != ' ' {
            let (x, y) = (i as i64 % columns, i as i64 / columns);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    let cell_w = i64::from(metrics.width_px()) / columns;
    let cell_h = i64::from(metrics.height_px()) / i64::from(frame.grid().rows());
    ((x1 - x0) * cell_w, (y1 - y0) * cell_h)
}

/// A field layer and an overlay box, each a quarter of the viewport wide and an eighth high,
/// centred, painted through `transform` (origin at the box centre).
fn paint_case(width: u32, height: u32, transform: &[TransformFn]) -> (CharFrame, ViewportMetrics) {
    let metrics = metrics(width, height);
    let (columns, rows) = (i64::from(metrics.columns()), i64::from(metrics.rows()));
    let box_cells = CellBox {
        x: columns * 3 / 8,
        y: rows * 7 / 16,
        width: columns / 4,
        height: rows / 8,
    };
    let source = letters(box_cells.width, box_cells.height);
    let mut dest = blank(metrics);
    let half = Offset::Fraction(ONE / 2);
    paint(
        &mut dest,
        metrics,
        &Paint {
            box_cells,
            transform: transform.to_vec(),
            origin: [half, half],
            opacity: ONE,
            mode: CompositeMode::Over,
        },
        &source,
        None,
    )
    .unwrap();
    (dest, metrics)
}

fn read_goldens() -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(GOLDENS).unwrap_or_default();
    let mut out = BTreeMap::new();
    let mut key = None;
    let mut body = String::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("== ") {
            if let Some(previous) = key.replace(name.to_owned()) {
                out.insert(previous, std::mem::take(&mut body).trim_end().to_owned());
            }
        } else if key.is_some() {
            body.push_str(line);
            body.push('\n');
        }
    }
    if let Some(previous) = key {
        out.insert(previous, body.trim_end().to_owned());
    }
    out
}

#[test]
fn rotated_and_scaled_layers_keep_physical_proportions_at_two_resolutions() {
    let rotate = [TransformFn::Rotate(90 * ONE)];
    let scale = [TransformFn::Scale {
        x: ONE / 2,
        y: ONE / 2,
    }];
    let mut produced = BTreeMap::new();
    for (width, height) in [(640_u32, 320_u32), (1280, 640)] {
        let (identity, metrics) = paint_case(width, height, &[]);
        let (w0, h0) = painted_extent_px(&identity, metrics);
        // Rotating by 90 degrees swaps the physical extents: no stretch on 1:2 cells.
        let (rotated, _) = paint_case(width, height, &rotate);
        let (w1, h1) = painted_extent_px(&rotated, metrics);
        let cell_w = i64::from(metrics.width_px() / metrics.columns());
        let cell_h = i64::from(metrics.height_px() / metrics.rows());
        assert!((w1 - h0).abs() <= cell_w, "{width}: {w1} vs {h0}");
        assert!((h1 - w0).abs() <= cell_h, "{width}: {h1} vs {w0}");
        let (scaled, _) = paint_case(width, height, &scale);
        let (w2, h2) = painted_extent_px(&scaled, metrics);
        assert!((2 * w2 - w0).abs() <= 2 * cell_w && (2 * h2 - h0).abs() <= 2 * cell_h);
        produced.insert(format!("rotate-90 {width}x{height}"), text(&rotated));
        produced.insert(format!("scale-0.5 {width}x{height}"), text(&scaled));
    }
    if std::env::var_os("UPDATE_GOLDENS").is_some() {
        let mut text = String::from(
            "# SDK-004 transform goldens: field/overlay boxes painted by inverse cell sampling.\n\
             # Regenerate with UPDATE_GOLDENS=1 only for an intended sampling change.\n",
        );
        for (name, body) in &produced {
            text.push_str(&format!("== {name}\n{body}\n"));
        }
        std::fs::write(GOLDENS, text).unwrap();
    }
    assert_eq!(
        produced,
        read_goldens(),
        "goldens differ (UPDATE_GOLDENS=1 to regenerate)"
    );
}

// --- export determinism -------------------------------------------------------------------------

/// An `overlay-layout` node whose label spins (`rotate`, alternate, ease-in-out) and pulses
/// its scale (`steps(4)`) while a second label fades: the motion a scene export replays.
fn spinning_overlay() -> (
    ascii_program::OverlayLayoutParams,
    Vec<ParamDecl>,
    StyleTables,
) {
    let params = ascii_program::decode_overlay_layout_at(
        &json!({"widgets": [
            {"id": "root", "type": "box"},
            {"id": "spin", "type": "text", "parent": 0, "text": "ABBA BAAB"},
            {"id": "fade", "type": "text", "parent": 0, "text": "BBBB"}
        ]}),
        None,
    )
    .unwrap();
    let rotate = |deg: i64| json!({"call": "rotate", "args": [{"angle": deg * Q}]});
    let scale = |factor: i64| json!({"call": "scale", "args": [num(factor), num(factor)]});
    let (decls, tables) = decode(&json!({"style": {
        "keyframes": [
            {"name": "spin", "stops": [
                {"at": 0, "decls": [{"prop": "transform", "value": {"calls": [rotate(0), scale(Q)]}}]},
                {"at": Q, "decls": [{"prop": "transform", "value": {"calls": [rotate(270), scale(2 * Q)]}}]}
            ]},
            {"name": "fade", "stops": [{"at": Q, "decls": [{"prop": "opacity", "value": num(0)}]}]}
        ],
        "animations": [
            {"keyframes": 0, "duration_ms": 1_700, "delay_ms": 250, "iterations": "infinite",
             "direction": "alternate", "fill_mode": "both", "play_state": "running",
             "easing": kw("ease-in-out")},
            {"keyframes": 1, "duration_ms": 900, "delay_ms": 0, "iterations": "infinite",
             "direction": "normal", "fill_mode": "none", "play_state": "running",
             "easing": {"call": "steps", "args": [{"int": 4}, kw("end")]}}
        ],
        "rules": [
            {"node": "hud", "widget": "root", "decls": [
                {"prop": "display", "value": kw("flex")},
                {"prop": "justify-content", "value": kw("space-around")},
                {"prop": "align-items", "value": kw("center")}
            ]},
            {"node": "hud", "widget": "spin", "decls": [{"prop": "animation", "value": {"anims": [0]}}]},
            {"node": "hud", "widget": "fade", "decls": [{"prop": "animation", "value": {"anims": [1]}}]}
        ]
    }}));
    (params, decls, tables)
}

#[test]
fn a_600_step_animated_scene_export_is_byte_identical_across_runs() {
    use ascii_scene::{
        ApprovedSnapshots, ExportContext, ExportSignalTrack, OverlayClock, OverlayLayoutGenerator,
        SceneParameters, SceneResourceBudget, SceneRuntime,
    };
    let glyphs = ascii_convert::build_glyph_table(
        &synthetic_font::synthetic_font(false),
        &ascii_convert::GlyphRepertoire::new("BA ").unwrap(),
        &ascii_convert::GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
        &ascii_core::Budget::new(1_000_000, 1_000_000, 1_000_000),
        &ascii_core::CancellationToken::new(),
    )
    .unwrap();
    let (params, decls, tables) = spinning_overlay();
    let generator = || {
        let mut tree = StyleTree::new();
        let hud = tree.add_layer(id("hud"), None).unwrap();
        let root = tree.add_widget(hud, id("root"), None).unwrap();
        for name in ["spin", "fade"] {
            tree.add_widget(hud, id(name), Some(root)).unwrap();
        }
        let engine = StyleEngine::new(tables.clone(), &decls, tree).unwrap();
        OverlayLayoutGenerator::new(
            &glyphs,
            "hud",
            params.clone(),
            engine,
            hud,
            OverlayClock::default(),
        )
        .unwrap()
    };
    let parameters = SceneParameters::new(7, 1.0, 0, 60, true).unwrap();
    let dimensions = SceneDimensions::new(48, 16).unwrap();
    let export = |steps: u64| {
        ExportContext::new(
            parameters,
            0,
            [9; 32],
            *glyphs.fingerprint(),
            ExportSignalTrack::IdleFallback,
        )
        .unwrap()
        .execute_frame_with(
            dimensions,
            steps,
            &SceneResourceBudget::default(),
            generator(),
        )
        .unwrap()
        .cells()
        .to_vec()
    };
    let first = export(600);
    assert_eq!(first, export(600), "byte-identical across two runs");
    // The scene really moves: frames along the way differ from the final one.
    assert_ne!(export(0), first);
    assert_ne!(export(45), export(90));
    // Live playback at 60 Hz reaches the same bytes at step 600.
    let mut live = SceneRuntime::try_new(
        parameters,
        dimensions,
        generator(),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    let step = std::time::Duration::from_nanos(1_000_000_000_u64.div_ceil(60));
    while live.simulation_step_count() < 600 {
        live.advance(step, &ApprovedSnapshots::empty()).unwrap();
    }
    assert_eq!(live.frame(), first.as_slice());
}
