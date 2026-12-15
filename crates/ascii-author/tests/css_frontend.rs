//! CSS front end (SDK-003): accept and reject fixtures, the cascade, inheritance, `var()`
//! cycles, constant folding and colour agreement between compile time and runtime.
//!
//! Compiled tables go through the canonical scene 1.4 encoder and decoder before the engine's
//! style evaluator ([`ascii_scene::style::StyleEngine`]) sees them, exactly as a package would.

use ascii_author::css::{ElementKind, LayerTree, ParamInfo, StyleInput, compile};
use ascii_author::{Code, Diagnostic};
use ascii_program::color::{self, MixSpace, Rgba8};
use ascii_program::fixed::ONE;
use ascii_program::style::{Leaf, PropertyName, StyleTables, Term, Unit, Value};
use ascii_program::{Ident, ParamDecl, SceneProgram, decode_sections, encode};
use ascii_scene::style::{
    Computed, CustomValue, ParamValue, SceneTime, StyleEngine, StyleEnv, StyleTree,
};
use ascii_scene::{
    ContrastPreference, MediaPreferences, SceneDimensions, SceneViewport, ViewportMetrics,
};
use serde_json::{Map, json};

const FIXTURE: &str = include_str!("fixtures/every-feature.css");

/// The layer tree the fixtures address:
///
/// ```text
/// group#world > field#stars.bg, particles#dust
/// overlay#hud.hud > box#card.label > text#title
///                 > clock#time
/// builtin#sky
/// ```
fn layer_tree() -> LayerTree {
    let mut tree = LayerTree::new();
    let world = tree.add("world", ElementKind::Group, &[], None).unwrap();
    tree.add("stars", ElementKind::Field, &["bg"], Some(world))
        .unwrap();
    tree.add("dust", ElementKind::Particles, &[], Some(world))
        .unwrap();
    let hud = tree
        .add("hud", ElementKind::Overlay, &["hud"], None)
        .unwrap();
    let card = tree
        .add("card", ElementKind::Box, &["label"], Some(hud))
        .unwrap();
    tree.add("title", ElementKind::Text, &[], Some(card))
        .unwrap();
    tree.add("time", ElementKind::Clock, &[], Some(hud))
        .unwrap();
    tree.add("sky", ElementKind::Builtin, &[], None).unwrap();
    tree
}

/// The engine's view of [`layer_tree`]: element indices are identical.
fn style_tree(tree: &LayerTree) -> StyleTree {
    let mut out = StyleTree::new();
    for (index, element) in tree.elements().iter().enumerate() {
        let added = if element.kind.is_widget() {
            let overlay = tree.overlay_of(index).unwrap();
            let parent = element.parent.filter(|p| *p != overlay);
            out.add_widget(overlay, element.id.clone(), parent)
        } else {
            out.add_layer(element.id.clone(), element.parent)
        };
        assert_eq!(added.unwrap(), index);
    }
    out
}

/// Author parameters: `tint` (colour, red), `layers` (int, 2) and `fade` (number, 0.75).
fn param_decls() -> Vec<ParamDecl> {
    let document = json!({
        "params": [
            {"id": "tint", "type": "color", "default": "#ff0000ff", "label": "Tint"},
            {"id": "layers", "type": "int", "default": 2, "min": 0, "max": 8, "label": "Layers"},
            {"id": "fade", "type": "number", "default": 49152, "min": 0, "max": 65536,
             "label": "Fade"}
        ]
    });
    decode_sections(&document).unwrap().unwrap().params.unwrap()
}

fn compile_with(source: &str, params: &[ParamDecl]) -> Result<StyleTables, Vec<Diagnostic>> {
    let tree = layer_tree();
    let infos: Vec<ParamInfo> = params.iter().map(ParamInfo::from).collect();
    compile(
        source,
        &StyleInput {
            tree: &tree,
            params: &infos,
        },
    )
    .map(|compiled| compiled.tables)
}

fn compile_ok(source: &str) -> StyleTables {
    compile_with(source, &param_decls()).unwrap_or_else(|diagnostics| {
        panic!(
            "unexpected diagnostics: {:#?}",
            diagnostics
                .iter()
                .map(|d| format!("{} {}", d.code, d.message))
                .collect::<Vec<_>>()
        )
    })
}

/// Encodes the tables into a scene 1.4 document and decodes them back canonically.
fn through_the_package_format(params: &[ParamDecl], tables: &StyleTables) -> SceneProgram {
    let program = SceneProgram {
        authoring: None,
        params: Some(params.to_vec()),
        style: Some(tables.clone()),
        programs: None,
    };
    let mut document = Map::new();
    encode::encode_sections(&program, &mut document);
    let decoded = decode_sections(&serde_json::Value::Object(document))
        .expect("compiled tables pass the canonical decoder")
        .unwrap();
    assert_eq!(decoded.style.as_ref(), Some(tables), "canonical round trip");
    decoded
}

fn engine(source: &str) -> StyleEngine {
    let params = param_decls();
    let tables = compile_ok(source);
    let decoded = through_the_package_format(&params, &tables);
    StyleEngine::new(
        decoded.style.clone().unwrap(),
        decoded.params(),
        style_tree(&layer_tree()),
    )
    .unwrap()
}

/// A grid of 8x16 DPI-independent pixel cells on a `width` x `height` output at `scale` %.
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

fn index(id: &str) -> usize {
    layer_tree()
        .elements()
        .iter()
        .position(|e| e.id.as_str() == id)
        .unwrap()
}

fn rgba(hex: u32) -> Rgba8 {
    hex.to_be_bytes()
}

// --- acceptance -------------------------------------------------------------------------------

#[test]
fn every_accepted_feature_compiles_and_evaluates() {
    let params = param_decls();
    let tables = compile_ok(FIXTURE);
    // Nine registered properties plus the unregistered ones the fixture declares.
    for name in [
        "--glow", "--pad", "--spin", "--beat", "--count", "--ratio", "--share", "--reach",
        "--ramp", "--accent", "--gutter", "--half", "--tint",
    ] {
        assert!(tables.property(name).is_some(), "{name} is declared");
    }
    assert_eq!(tables.properties.len(), 13);
    assert!(tables.conditions.len() >= 6);
    // Six conditional rules: `not print and (...)` negates the whole query, so on a screen it
    // folds to an unconditional rule (CSS Media Queries 4).
    assert_eq!(tables.rules.iter().filter(|r| r.when.is_some()).count(), 6);
    // This fixture declares no motion.
    assert!(tables.keyframes.is_empty() && tables.animations.is_empty());
    assert!(tables.transitions.is_empty());

    let decoded = through_the_package_format(&params, &tables);
    let mut engine = StyleEngine::new(
        decoded.style.clone().unwrap(),
        decoded.params(),
        style_tree(&layer_tree()),
    )
    .unwrap();
    assert!(engine.relayout(env(1920, 1080, 100)));

    let stars = engine.computed(index("stars")).unwrap();
    assert_eq!(stars.background_color(), rgba(0x0000_00cc));
    // `opacity: 90%` from `group#world > field#stars.bg` (1,1,2) beats the later, always-true
    // `@media not print and (...) { #stars { opacity: 0.5 } }` (1,0,0) on specificity.
    assert_eq!(stars.opacity(), 58_982);
    assert_eq!(stars.z_index(), Some(1));
    assert_eq!(stars.keyword("object-fit"), Some("cover"));
    assert_eq!(stars.keyword("mix-blend-mode"), Some("plus-lighter"));
    assert!(stars.background_image().is_some());
    // `@media screen and (min-width: 1200px), ...` holds at 1920 px.
    assert_eq!(stars.keyword("--glyph-set"), Some("braille"));
    // `--pad` is registered with `inherits: false` and set on #stars only.
    assert!(matches!(
        stars.custom("--pad"),
        Some(CustomValue::Scalar(_))
    ));

    // `#world particles`: z-index: calc(var(--count) * 2 + var(--param-layers)) = 3 * 2 + 2.
    let dust = engine.computed(index("dust")).unwrap();
    assert_eq!(dust.z_index(), Some(8));
    assert_eq!(dust.opacity(), 49_152); // var(--param-fade)
    assert_eq!(dust.glyph_ramp(), &[' ', '.', 'o', 'O', '@']);

    // `:root` values inherit into the overlay's widgets.
    let root = engine.root();
    assert_eq!(root.color(), [200, 220, 255, 255]);
    assert_eq!(root.keyword("text-align"), Some("center"));
    let title = engine.computed(index("title")).unwrap();
    assert_eq!(title.keyword("text-align"), Some("center"));
    // `color: var(--accent)` where `--accent: oklch(70% 0.15 200)`.
    let accent = color::oklab_to_srgb8(
        color::oklch_to_oklab(color::Oklch {
            l: color::UNIT * 7 / 10,
            c: color::UNIT * 15 / 100,
            h: 200 * i64::from(ONE),
        }),
        255,
    );
    assert_eq!(title.color(), accent);

    // `#hud clock`: color: var(--tint) = color-mix(in oklab, var(--param-tint), white 15%).
    let time = engine.computed(index("time")).unwrap();
    assert_eq!(
        time.color(),
        color::mix(
            MixSpace::Oklab,
            [255, 0, 0, 255],
            [255, 255, 255, 255],
            ONE * 15 / 100
        )
    );
    assert_eq!(time.keyword("display"), Some("flex"));
}

// --- rejection --------------------------------------------------------------------------------

/// One rejecting fixture per unsupported feature: the documented code and the exact span.
const REJECTIONS: &[(&str, Code, &str)] = &[
    ("@import \"a.css\";", Code::Css004, "@import"),
    ("@font-face { font-family: x; }", Code::Css004, "@font-face"),
    ("@layer base;", Code::Css004, "@layer"),
    ("@page { margin: 0; }", Code::Css004, "@page"),
    (
        "@supports (display: grid) { #stars { opacity: 1; } }",
        Code::Css004,
        "@supports",
    ),
    (
        "@keyframes spin { from { display: none; } } #stars { animation: spin 1s; }",
        Code::Css010,
        "display: none",
    ),
    ("#stars:hover { opacity: 1; }", Code::Css005, ":hover"),
    ("[data-x] { opacity: 1; }", Code::Css005, "[data-x]"),
    ("* { opacity: 1; }", Code::Css005, "*"),
    ("#stars + #dust { opacity: 1; }", Code::Css005, "+"),
    ("#stars ~ #dust { opacity: 1; }", Code::Css005, "~"),
    (
        "#stars { opacity: 1 !important; }",
        Code::Css009,
        "!important",
    ),
    ("#stars { border: 1px solid red; }", Code::Css006, "border"),
    (
        "#stars { font-family: serif; }",
        Code::Css006,
        "font-family",
    ),
    ("#stars { width: 10furlongs; }", Code::Css007, "10furlongs"),
    ("#stars { width: 10em; height: 2Q; }", Code::Css007, "2Q"),
    (
        "#stars { background-image: url(a.png); }",
        Code::Css008,
        "url(a.png)",
    ),
    (
        "#stars { width: env(safe-area-inset-left); }",
        Code::Css008,
        "env(",
    ),
    ("#stars { width: attr(data-w); }", Code::Css008, "attr("),
    (
        "#stars { background-image: image(red); }",
        Code::Css008,
        "image(",
    ),
    (
        "#stars { width: calc(10px * 2vw); }",
        Code::Css011,
        "10px * 2vw",
    ),
    (
        "#stars { width: calc(10px + 2); }",
        Code::Css011,
        "10px + 2",
    ),
    (
        "#stars { width: calc(10px / 2px); }",
        Code::Css011,
        "10px / 2px",
    ),
    (
        ":root { --a: var(--b); --b: var(--a); } #stars { width: var(--a); }",
        Code::Css012,
        "--a",
    ),
    ("#stars { width: var(--nope); }", Code::Css013, "--nope"),
    (
        "#stars { color: var(--param-missing); }",
        Code::Css013,
        "--param-missing",
    ),
    (
        "@property --x { syntax: \"<length>\"; inherits: maybe; initial-value: 1px; }",
        Code::Css015,
        "maybe",
    ),
    (
        "@media (min-width: red) { #stars { opacity: 1; } }",
        Code::Css016,
        "red",
    ),
    (
        "@media (hover: hover) { #stars { opacity: 1; } }",
        Code::Css016,
        "hover",
    ),
    (
        "@container nope (width > 1px) { #stars { opacity: 1; } }",
        Code::Css017,
        "nope",
    ),
    ("#stars { color: rgb(1 2); }", Code::Css018, "rgb(1 2)"),
    ("#stars { color: blurple; }", Code::Css018, "blurple"),
    ("#stars { color: #12345; }", Code::Css018, "#12345"),
    (
        "#stars { background-image: linear-gradient(red); }",
        Code::Css019,
        "linear-gradient(red)",
    ),
    ("#stars { transform: skew(1deg); }", Code::Css010, "skew("),
    (
        "#stars { transform: rotate(1e9deg); }",
        Code::Css010,
        "1e9deg",
    ),
    ("#stars { animation: spin 1s; }", Code::Css010, "spin"),
    (
        "#stars { transition: display 1s; }",
        Code::Css010,
        "display",
    ),
    (
        "#stars { animation-timing-function: steps(0); }",
        Code::Css010,
        "0",
    ),
    ("#stars { object-fit: fill; }", Code::Css010, "fill"),
    (
        "#stars { flex-direction: row; }",
        Code::Css022,
        "flex-direction: row",
    ),
    ("#stars { opacity: 1 }}", Code::Css003, "}"),
];

#[test]
fn each_unsupported_feature_has_its_code_and_span() {
    let mut failures = Vec::new();
    for (source, code, span_text) in REJECTIONS {
        match compile_with(source, &param_decls()) {
            Ok(_) => failures.push(format!("accepted: {source}")),
            Err(diagnostics) => {
                let first = &diagnostics[0];
                let text = first.primary.span.text(source);
                if first.code != *code || text != *span_text {
                    failures.push(format!(
                        "{source}: got {} at {text:?} ({}), want {code} at {span_text:?}",
                        first.code, first.message
                    ));
                }
                assert!(first.is_error());
                assert!(first.code.as_str().starts_with("SDK-CSS"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn rejections_render_with_file_line_and_column() {
    let source = "#stars {\n  opacity: 1 !important;\n}\n";
    let diagnostics = compile_with(source, &param_decls()).unwrap_err();
    let file = ascii_author::SourceFile::new("scene.css", source);
    let text = diagnostics[0].render(&file);
    assert!(text.contains("error[SDK-CSS009]"), "{text}");
    assert!(text.contains("scene.css:2:14"), "{text}");
    let json = diagnostics[0].to_json(&file);
    assert_eq!(json["code"], "SDK-CSS009");
}

#[test]
fn input_caps_are_256_kib_and_depth_32() {
    let at_limit = format!("/*{}*/", "x".repeat(256 * 1024 - 4));
    assert_eq!(at_limit.len(), 256 * 1024);
    assert!(compile_with(&at_limit, &[]).is_ok());
    let over = format!("/*{}*/", "x".repeat(256 * 1024 - 3));
    let diagnostics = compile_with(&over, &[]).unwrap_err();
    assert_eq!(diagnostics[0].code, Code::Css001);
    assert_eq!(diagnostics[0].primary.span.start, 256 * 1024);

    let nested = |depth: usize| {
        format!(
            "#stars {{ width: {}1px{}; }}",
            "calc(".repeat(depth),
            ")".repeat(depth)
        )
    };
    // The declaration block is one level; 31 calc() levels fit inside depth 32.
    assert!(compile_with(&nested(31), &[]).is_ok());
    let diagnostics = compile_with(&nested(32), &[]).unwrap_err();
    assert_eq!(diagnostics[0].code, Code::Css002);
    // 1,000-deep nesting fails fast with the same code, never a stack overflow.
    let diagnostics = compile_with(&nested(1_000), &[]).unwrap_err();
    assert_eq!(diagnostics[0].code, Code::Css002);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn diagnostics_are_collected_up_to_the_cap() {
    let source = "#stars { border: 0; }\n".repeat(100);
    let diagnostics = compile_with(&source, &[]).unwrap_err();
    assert_eq!(diagnostics.len(), ascii_author::css::MAX_DIAGNOSTICS);
    assert!(diagnostics.iter().all(|d| d.code == Code::Css006));
}

// --- cascade, inheritance and var() -----------------------------------------------------------

#[test]
fn specificity_then_source_order_decides() {
    let mut engine = engine(
        "#stars { opacity: 0.25; }
         field.bg { opacity: 0.5; }
         .bg { opacity: 0.75; }
         field { opacity: 1; }
         .bg { z-index: 1; }
         .bg { z-index: 2; }
         #world > .bg { z-index: 3; }
         field { z-index: 4; }",
    );
    engine.relayout(env(1920, 1080, 100));
    let stars = engine.computed(index("stars")).unwrap();
    assert_eq!(stars.opacity(), ONE / 4, "the id selector wins");
    // (1,1,0) beats (0,1,0) whatever the order; (0,0,1) loses to both.
    assert_eq!(stars.z_index(), Some(3));
}

#[test]
fn inherited_and_custom_properties_flow_down_the_layer_tree() {
    let mut engine = engine(
        "@property --solo { syntax: \"<length>\"; inherits: false; initial-value: 1px; }
         @property --shared { syntax: \"<length>\"; inherits: true; initial-value: 1px; }
         :root { color: red; --plain: 7px; }
         #world { color: lime; opacity: 0.5; --solo: 9px; --shared: 9px; --plain: 3px; }
         #hud { --plain: 5px; }
         #stars { width: var(--solo); height: var(--shared); left: var(--plain); }
         text { letter-spacing: var(--plain); width: var(--unset, 4px); }",
    );
    engine.relayout(env(1920, 1080, 100));
    let stars = engine.computed(index("stars")).unwrap();
    assert_eq!(
        stars.color(),
        [0, 255, 0, 255],
        "color inherits from #world"
    );
    assert_eq!(stars.opacity(), ONE, "opacity does not inherit");
    // `--solo` does not inherit: #stars sees the initial 1px; `--shared` does.
    assert_eq!(stars.length_px("width"), Some(ONE));
    assert_eq!(stars.length_px("height"), Some(9 * ONE));
    assert_eq!(
        stars.length_px("left"),
        Some(3 * ONE),
        "unregistered properties inherit"
    );
    let title = engine.computed(index("title")).unwrap();
    assert_eq!(
        title.color(),
        [255, 0, 0, 255],
        "widgets inherit from :root"
    );
    assert_eq!(
        title.length_px("letter-spacing"),
        Some(5 * ONE),
        "through the overlay and the box"
    );
    assert_eq!(title.length_px("width"), Some(4 * ONE), "var() fallback");
}

#[test]
fn var_cycles_are_rejected_with_the_cycle_in_the_message() {
    for (source, cycle) in [
        (":root { --a: var(--a); }", "--a -> --a"),
        (
            ":root { --a: var(--b); --b: calc(var(--c) + 1px); --c: var(--a); }",
            "--a -> --b -> --c -> --a",
        ),
        (
            ":root { --a: var(--b, 1px); --b: var(--a, 2px); }",
            "--a -> --b -> --a",
        ),
    ] {
        let diagnostics = compile_with(source, &[]).unwrap_err();
        assert_eq!(diagnostics[0].code, Code::Css012, "{source}");
        assert!(
            diagnostics[0].message.contains(cycle),
            "{source}: {}",
            diagnostics[0].message
        );
    }
    // A var() that only looks like a cycle across elements is fine.
    assert!(compile_with(":root { --a: 1px; } #world { --b: var(--a); }", &[]).is_ok());
}

#[test]
fn user_parameter_overrides_apply_on_the_next_relayout() {
    let mut engine = engine("#stars { color: var(--param-tint); z-index: var(--param-layers); }");
    let at = env(1920, 1080, 100);
    engine.relayout(at);
    assert_eq!(
        engine.computed(index("stars")).unwrap().color(),
        [255, 0, 0, 255]
    );
    engine
        .set_param(
            &Ident::new("tint").unwrap(),
            ParamValue::Color([0, 0, 255, 255]),
        )
        .unwrap();
    engine
        .set_param(&Ident::new("layers").unwrap(), ParamValue::Int(7))
        .unwrap();
    assert!(engine.relayout(at), "a parameter change recomputes");
    let stars = engine.computed(index("stars")).unwrap();
    assert_eq!(stars.color(), [0, 0, 255, 255]);
    assert_eq!(stars.z_index(), Some(7));
    // Out-of-range overrides are refused.
    assert!(
        engine
            .set_param(&Ident::new("layers").unwrap(), ParamValue::Int(99))
            .is_err()
    );
}

#[test]
fn sdk_defaults_apply_without_rules() {
    let mut engine = engine("");
    engine.relayout(env(1920, 1080, 100));
    let stars = engine.computed(index("stars")).unwrap();
    assert_eq!(stars.opacity(), ONE);
    assert_eq!(stars.z_index(), None);
    assert!(stars.visible() && stars.rendered());
    assert_eq!(
        stars.glyph_ramp().iter().collect::<String>(),
        ascii_scene::style::DEFAULT_GLYPH_RAMP
    );
}

// --- values -----------------------------------------------------------------------------------

fn first_decl(tables: &StyleTables, prop: &str) -> Value {
    tables
        .rules
        .iter()
        .flat_map(|r| &r.decls)
        .find(|d| matches!(&d.prop, PropertyName::Supported(p) if p.name == prop))
        .map(|d| d.value.clone())
        .unwrap_or_else(|| panic!("no {prop}"))
}

#[test]
fn constant_calc_subtrees_fold_at_compile_time() {
    let tables = compile_ok(
        "#stars { width: calc(2px * 3 + 4px); height: min(10px, max(2px, 3px * 2)); \
         z-index: calc(2 * 3 + 1); opacity: calc(1 / 4); }",
    );
    assert_eq!(
        first_decl(&tables, "width"),
        Value::Term(Term::Leaf(Leaf::Len {
            value: 10 * ONE,
            unit: Unit::Px
        }))
    );
    assert_eq!(
        first_decl(&tables, "height"),
        Value::Term(Term::Leaf(Leaf::Len {
            value: 6 * ONE,
            unit: Unit::Px
        }))
    );
    assert_eq!(
        first_decl(&tables, "z-index"),
        Value::Term(Term::Leaf(Leaf::Int(7)))
    );
    assert_eq!(
        first_decl(&tables, "opacity"),
        Value::Term(Term::Leaf(Leaf::Num(ONE / 4)))
    );
    // Mixed units stay an expression for the viewport layer to evaluate.
    let tables = compile_ok("#stars { width: calc(50vw - 2rem); }");
    assert!(matches!(
        first_decl(&tables, "width"),
        Value::Term(Term::Expr(_))
    ));
}

/// The colour-space fixture table: every pair must agree exactly.
const COLOUR_TABLE: &[(&str, &str)] = &[
    ("color-mix(in srgb, red, blue)", "srgb"),
    ("color-mix(in srgb, red 25%, blue)", "srgb"),
    ("color-mix(in oklab, red, blue 30%)", "oklab"),
    ("color-mix(in oklab, #10203080, white)", "oklab"),
    ("color-mix(in oklch, red, blue 30%)", "oklch"),
    ("color-mix(in oklch, red, white 50%)", "oklch"),
    ("color-mix(in oklch shorter hue, red, lime)", "oklch"),
];

#[test]
fn folded_colours_equal_runtime_colours() {
    for (folded, space) in COLOUR_TABLE {
        // Folded: every operand is a constant, so the compiler emits one colour leaf.
        let tables = compile_ok(&format!("#stars {{ color: {folded}; }}"));
        let Value::Term(Term::Leaf(Leaf::Color(at_compile_time))) = first_decl(&tables, "color")
        else {
            panic!("{folded} did not fold");
        };
        // Runtime: the first operand comes from a parameter, so the engine mixes at relayout.
        let first = folded
            .split_once(", ")
            .map(|(_, rest)| rest.split([' ', ',']).next().unwrap())
            .unwrap();
        let runtime_source = format!(
            "#stars {{ color: {}; }}",
            folded.replacen(first, "var(--param-tint)", 1)
        );
        let mut decls = param_decls();
        let operand = compile_ok(&format!("#stars {{ color: {first}; }}"));
        let Value::Term(Term::Leaf(Leaf::Color(operand))) = first_decl(&operand, "color") else {
            panic!("{first} is a constant colour");
        };
        if let ascii_program::ParamKind::Color { default } = &mut decls[0].kind {
            *default = operand;
        }
        let tables = compile_with(&runtime_source, &decls).unwrap();
        assert!(
            matches!(first_decl(&tables, "color"), Value::Term(Term::Expr(_))),
            "{runtime_source} stays an expression"
        );
        let decoded = through_the_package_format(&decls, &tables);
        let mut engine = StyleEngine::new(
            decoded.style.clone().unwrap(),
            decoded.params(),
            style_tree(&layer_tree()),
        )
        .unwrap();
        engine.relayout(env(1920, 1080, 100));
        let at_runtime = engine.computed(index("stars")).unwrap().color();
        assert_eq!(at_compile_time, at_runtime, "{folded} ({space})");
    }
}

#[test]
fn colour_constructors_match_css() {
    for (source, expected) in [
        ("#f80", [255, 136, 0, 255]),
        ("#ff880080", [255, 136, 0, 128]),
        ("rebeccapurple", [0x66, 0x33, 0x99, 255]),
        ("transparent", [0, 0, 0, 0]),
        ("rgb(255 128 0 / 50%)", [255, 128, 0, 128]),
        ("rgba(255, 0, 0, 0.5)", [255, 0, 0, 128]),
        ("hsl(120deg 100% 25%)", [0, 128, 0, 255]),
        ("hsl(0.5turn, 100%, 50%)", [0, 255, 255, 255]),
        ("hwb(0 0% 0%)", [255, 0, 0, 255]),
        ("hwb(240 20% 20%)", [51, 51, 204, 255]),
        ("oklab(1 0 0)", [255, 255, 255, 255]),
        ("oklab(0 0 0)", [0, 0, 0, 255]),
        ("oklch(62.8% 0.2577 29.23)", [255, 0, 0, 255]),
        ("oklch(45.2% 0.3132 264.05)", [0, 0, 255, 255]),
    ] {
        let tables = compile_ok(&format!("#stars {{ color: {source}; }}"));
        assert_eq!(
            first_decl(&tables, "color"),
            Value::Term(Term::Leaf(Leaf::Color(expected))),
            "{source}"
        );
    }
}

#[test]
fn compilation_is_deterministic_and_cancellable() {
    let first = compile_ok(FIXTURE);
    let second = compile_ok(FIXTURE);
    assert_eq!(first, second);
    let tree = layer_tree();
    let infos: Vec<ParamInfo> = param_decls().iter().map(ParamInfo::from).collect();
    let input = StyleInput {
        tree: &tree,
        params: &infos,
    };
    assert_eq!(
        ascii_author::css::compile_with_cancel(FIXTURE, &input, &|| true),
        Err(ascii_author::css::CompileFailure::Cancelled)
    );
}

#[test]
fn computed_values_are_exposed_to_nodes() {
    let mut engine = engine(
        ":root { --speed: calc(var(--param-fade) * 2); --edge: 2ch; }
         #stars { background-image: linear-gradient(90deg, red, blue); }",
    );
    engine.relayout(env(1920, 1080, 100));
    let stars = engine.computed(index("stars")).unwrap();
    // Custom properties reach programs and nodes as scalars.
    assert!(matches!(
        stars.custom("--speed"),
        Some(CustomValue::Scalar(_))
    ));
    assert!(stars.custom("--edge").is_some());
    // Gradients sample to cell colours: the left edge is red, the right edge blue.
    let gradient = stars.background_image().unwrap();
    let cells = gradient.render(4, 1, 8, 16);
    assert_eq!(cells.len(), 4);
    assert!(
        cells[0][0] > cells[0][2] && cells[3][2] > cells[3][0],
        "{cells:?}"
    );
    assert!(matches!(
        stars.value("background-image"),
        Some(Computed::Gradient(_))
    ));
}

#[test]
fn high_contrast_and_reduced_motion_preferences_flip_rules() {
    let mut engine = engine(
        "@media (prefers-contrast: more) { :root { color: white; } }
         @media (prefers-reduced-motion: reduce) { #stars { opacity: 0.5; } }",
    );
    let mut at = env(1920, 1080, 100);
    engine.relayout(at);
    assert!(engine.active_rules().is_empty());
    assert_eq!(engine.computed(index("stars")).unwrap().opacity(), ONE);
    at.preferences = MediaPreferences {
        reduced_motion: true,
        contrast: ContrastPreference::More,
    };
    assert!(engine.relayout(at), "a preference change is a re-layout");
    assert_eq!(engine.active_rules().len(), 2);
    assert_eq!(engine.root().color(), [255, 255, 255, 255]);
    assert_eq!(engine.computed(index("stars")).unwrap().opacity(), ONE / 2);
}

// --- motion (SDK-004) ---------------------------------------------------------------------------

fn codes(source: &str) -> Vec<Code> {
    compile_with(source, &param_decls())
        .err()
        .unwrap_or_default()
        .iter()
        .map(|d| d.code)
        .collect()
}

#[test]
fn animation_keyframes_compile_and_sample_through_the_engine() {
    let source = "
        @keyframes fade {
            from { opacity: 0; }
            50% { opacity: 1; animation-timing-function: steps(2, end); }
            to { opacity: 0.5; }
        }
        @keyframes unused { to { opacity: 1; } }
        #stars { animation: fade 1s linear 2 alternate forwards; }
    ";
    let tables = compile_ok(source);
    assert_eq!(
        tables.keyframes.len(),
        1,
        "unreferenced keyframes are dropped"
    );
    assert_eq!(tables.keyframes[0].stops.len(), 3);
    assert_eq!(tables.animations.len(), 1);
    let mut engine = engine(source);
    let at = |engine: &mut StyleEngine, step: u64| {
        engine.advance(SceneTime::new(step, 60));
        engine.computed(index("stars")).unwrap().opacity()
    };
    assert!(engine.relayout(env(1920, 1080, 100)));
    assert!(!engine.is_static());
    assert_eq!(at(&mut engine, 0), 0);
    // 250 ms: first half, linear, local progress 1/2.
    assert_eq!(at(&mut engine, 15), ONE / 2);
    // 750 ms: second half, steps(2, end) at local 1/2 jumps to 1/2: mix(1, 0.5, 0.5).
    assert_eq!(at(&mut engine, 45), ONE * 3 / 4);
    // 1250 ms: the alternate iteration runs backwards from 100%.
    assert_eq!(at(&mut engine, 75), ONE * 3 / 4);
    // Two iterations end reversed at 0%, held by `forwards`; the scene is static after.
    assert_eq!(at(&mut engine, 120), 0);
    assert!(engine.is_static());
    assert_eq!(at(&mut engine, 600), 0);
}

#[test]
fn animation_longhands_layer_over_the_unconditional_shorthand() {
    let tables = compile_ok(
        "
        @keyframes fade { to { opacity: 0; } }
        #stars { animation: fade 1s ease-in infinite; }
        @media (max-width: 1000px) { #stars { animation-duration: 2s; } }
        ",
    );
    let durations: Vec<i32> = tables.animations.iter().map(|a| a.duration_ms).collect();
    assert_eq!(durations, vec![1_000, 2_000]);
    assert!(tables.animations.iter().all(|a| a.keyframes == 0));
    assert_eq!(
        tables.animations[1].iterations,
        ascii_program::style::Iterations::Infinite
    );
}

#[test]
fn animation_transition_all_expands_to_declared_animatable_properties() {
    let tables =
        compile_ok("#stars { opacity: 0.5; width: 10px; z-index: 2; transition: all 1s; }");
    let mut names: Vec<&str> = tables.transitions.iter().map(|t| t.prop.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, vec!["opacity", "width"]);
    let transform =
        compile_ok("#stars { transform: rotate(10deg) scale(2); transition: transform 250ms; }");
    assert_eq!(transform.transitions.len(), 1);
}

#[test]
fn animation_limits_are_enforced_at_compile_time() {
    // 20 animated custom properties bound by four animations: 80 bindings > 64.
    let props: String = (0..20).map(|i| format!("--a{i}: 1;")).collect();
    let wide = format!(
        "@keyframes k {{ to {{ {props} }} }} #stars {{ animation: k 1s, k 2s, k 3s, k 4s; }}"
    );
    assert!(codes(&wide).contains(&Code::Css020), "binding limit");
    let three =
        format!("@keyframes k {{ to {{ {props} }} }} #stars {{ animation: k 1s, k 2s, k 3s; }}");
    assert!(
        compile_with(&three, &param_decls()).is_ok(),
        "60 bindings are accepted"
    );
    // 17 keyframe stops.
    let stops: String = (0..17)
        .map(|i| format!("{}% {{ opacity: 0; }}", i * 5))
        .collect();
    assert!(
        codes(&format!(
            "@keyframes k {{ {stops} }} #stars {{ animation: k 1s; }}"
        ))
        .contains(&Code::Css020)
    );
    // 33 referenced keyframes blocks.
    let blocks: String = (0..33)
        .map(|i| format!("@keyframes k{i} {{ to {{ opacity: 0; }} }}"))
        .collect();
    let uses: String = (0..33)
        .map(|i| format!("@media (min-width: {i}px) {{ #stars {{ animation: k{i} 1s; }} }}"))
        .collect();
    assert!(codes(&format!("{blocks}{uses}")).contains(&Code::Css020));
    // 17 animations in one list.
    let list = vec!["k 1s"; 17].join(", ");
    assert!(
        codes(&format!(
            "@keyframes k {{ to {{ opacity: 0; }} }} #stars {{ animation: {list}; }}"
        ))
        .contains(&Code::Css020)
    );
}

/// SDK-005: grid tracks (`repeat()`, `fr`, lengths), line placement and a container query on a
/// box widget compile, survive the package format and lay out through the scene engine.
#[test]
fn overlay_grid_and_widget_container_queries_lay_out_through_the_engine() {
    let source = "
        #card {
            display: grid;
            grid-template-columns: repeat(2, 1fr) 6ch;
            grid-template-rows: 2lh;
            column-gap: 1ch;
            width: 50%;
        }
        #title { grid-column: 2 / -1; grid-row: 1; }
        @container card (width > 60ch) { #title { grid-column: 1; } }
    ";
    let tables = compile_ok(source);
    let mut engine = engine(source);
    let params = ascii_program::decode_overlay_layout_at(
        &json!({"widgets": [
            {"id": "card", "type": "box"},
            {"id": "title", "type": "text", "parent": 0, "text": "hello"}
        ]}),
        None,
    )
    .unwrap();
    assert!(tables.rules.iter().any(|rule| rule.widget.is_some()));
    let lay_out = |engine: &mut StyleEngine, width: u32| {
        let env = env(width, 160, 100);
        engine.relayout(env);
        // The fixture's `#time` is a second root; this overlay node lays out `#card` only.
        let styles: Vec<_> = ["card", "title"]
            .iter()
            .map(|id| engine.computed(index(id)).unwrap())
            .collect();
        let texts = vec![Vec::new(), "hello".chars().collect()];
        let (boxes, _) = ascii_scene::lay_out_overlay(
            &params,
            &styles,
            &texts,
            engine.computed(index("hud")).unwrap().box_cells(),
            env.metrics,
        );
        engine.set_widget_boxes(&[
            (index("card"), boxes[0].border),
            (index("title"), boxes[1].border),
        ]);
        boxes
    };
    // 800 px = 100 columns: the card is 50 wide; tracks (50 - 6 - 2) / 2 = 21 each, so the
    // title spans lines 2 to the last: x = 22, width 21 + 1 + 6.
    let boxes = lay_out(&mut engine, 800);
    assert_eq!((boxes[0].border.x, boxes[0].border.width), (0, 50));
    assert_eq!(
        (
            boxes[1].border.x,
            boxes[1].border.width,
            boxes[1].border.height
        ),
        (22, 28, 2)
    );
    // 1600 px = 200 columns: the card (100 wide) matches the container query on the next
    // pass, and the title moves to the first track: (100 - 6 - 2) / 2 = 46.
    lay_out(&mut engine, 1600);
    let boxes = lay_out(&mut engine, 1600);
    assert_eq!((boxes[1].border.x, boxes[1].border.width), (0, 46));
}

/// `animation: none` and `transition: none` compile to the keyword `none`, which the package
/// format accepts, rather than an empty list, which it rejects (found by SDK-007's verify-on-emit).
#[test]
fn motion_none_compiles_to_the_none_keyword() {
    let tables = compile_ok(
        "@keyframes fade { from { opacity: 0; } to { opacity: 1; } } \
         #stars { animation: fade 1s; transition: opacity 1s; } \
         @media (orientation: portrait) { #stars { animation: none; transition: none; } }",
    );
    let none = |prop: &str| {
        tables
            .rules
            .iter()
            .flat_map(|rule| &rule.decls)
            .filter(|decl| matches!(&decl.prop, PropertyName::Supported(p) if p.name == prop))
            .any(|decl| matches!(&decl.value, Value::Term(Term::Leaf(Leaf::Kw(kw))) if kw.as_str() == "none"))
    };
    assert!(none("animation"), "{:#?}", tables.rules);
    assert!(none("transition"), "{:#?}", tables.rules);
    through_the_package_format(&param_decls(), &tables);
}
