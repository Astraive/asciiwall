//! Oracles of the `author_css`, `author_ts` and `author_pipeline` targets (SDK-012).
//!
//! Every oracle panics on a violation, so libFuzzer and the stable sweeps in
//! `crates/ascii-author/tests/fuzz_sweeps.rs` report the same failures:
//!
//! - **CSS**: no panic; either diagnostics, or style tables that pass the canonical scene 1.4
//!   decoder and round-trip through it unchanged; two compilations are identical.
//! - **TS**: no panic (a worker-thread panic surfaces as the "failed unexpectedly" diagnostic and
//!   counts as one); diagnostics or a typed HIR, never both an error and a module; two checks
//!   are identical.
//! - **Pipeline**: TS + CSS -> build, exactly as `asciiwall build` runs it (with the package
//!   validator as the engine check). A build that succeeds produces a document that the package
//!   validator accepts (which re-runs decoding, binding validation, verification and the import
//!   preflight) and that carries its program sections, whose programs verify again and run in
//!   the VM within their static cost; an `SDK-IR001` diagnostic (the compiler's output rejected
//!   by the engine) is a failure; two builds are byte-identical.
//!
//! Shared by the fuzz targets and the sweeps via `#[path]`.

#![allow(dead_code)]

use std::sync::atomic::AtomicBool;

use ascii_author::css::{ElementKind, LayerTree, ParamInfo, StyleInput, compile};
use ascii_author::{
    BuildInput, BuildOutput, Code, Diagnostic, EngineRejection, TsLimits, build_validated,
    check_module_with,
};
use ascii_program::{ParamDecl, SceneProgram, decode_sections, encode};

/// Largest input the targets accept; larger inputs only exercise the size checks.
pub const MAX_INPUT_BYTES: usize = 256 * 1024;

/// Tokens the CSS mutator inserts: selectors, at-rules, properties, functions, units and the
/// openers whose repetition builds deep nesting.
pub const CSS_DICT: &[&str] = &[
    "{",
    "}",
    "(",
    ")",
    "[",
    "]",
    ";",
    ":",
    ",",
    "/*",
    "*/",
    "\"",
    "'",
    "\\",
    "@media",
    "@container",
    "@supports",
    "@keyframes",
    "@property",
    "@layer",
    "@import",
    "@scope",
    " and ",
    " or ",
    " not ",
    "only screen",
    "(min-width: 600px)",
    "(orientation: portrait)",
    "(prefers-reduced-motion: reduce)",
    "(aspect-ratio > 2/1)",
    "(resolution >= 1.5dppx)",
    "#stars",
    ".bg",
    "#hud",
    "#card",
    "#title",
    "#time",
    "#sky",
    "#world",
    "#dust",
    "field",
    "particles",
    "overlay",
    ">",
    "+",
    "~",
    "*",
    ":root",
    ":hover",
    "::before",
    "&",
    "--warp",
    "--n",
    "--c",
    "--a",
    "--param-tint",
    "--param-layers",
    "--param-fade",
    "var(",
    "var(--warp, ",
    "calc(",
    "min(",
    "max(",
    "clamp(",
    "color-mix(in oklab, ",
    "rgb(",
    "rgba(",
    "hsl(",
    "hwb(",
    "oklab(",
    "oklch(",
    "linear-gradient(",
    "radial-gradient(",
    "translate(",
    "rotate(",
    "scale(",
    "steps(",
    "cubic-bezier(",
    "env(",
    "attr(",
    "url(",
    "1px",
    "2vw",
    "50vh",
    "10vmin",
    "1rem",
    "3ch",
    "45deg",
    "1turn",
    "2rad",
    "200ms",
    "1s",
    "50%",
    "1fr",
    "auto",
    "none",
    "inherit",
    "initial",
    "unset",
    "!important",
    "#fff",
    "#ffb547",
    "#12345678",
    "transparent",
    "currentcolor",
    "red",
    "opacity",
    "color",
    "background",
    "inset",
    "transform",
    "animation",
    "animation-name",
    "animation-duration",
    "transition",
    "display",
    "flex",
    "flex-direction",
    "justify-content",
    "align-items",
    "gap",
    "grid-template-columns",
    "width",
    "height",
    "padding",
    "margin",
    "font-size",
    "z-index",
    "mix-blend-mode",
    "glyph-ramp",
    "syntax: '<number>'",
    "inherits: true",
    "initial-value: 0",
    "from",
    "to",
    "infinite",
    "alternate",
    "ease-in-out",
    "\u{0}",
    "\u{feff}",
    "\u{1f600}",
    "e+",
    "1e-",
    "-.",
    "+.5",
];

/// Tokens the TS mutator inserts.
pub const TS_DICT: &[&str] = &[
    "{",
    "}",
    "(",
    ")",
    "[",
    "]",
    ";",
    ",",
    ":",
    "=>",
    "=",
    "==",
    "===",
    "!==",
    "?",
    "?.",
    "??",
    "...",
    "`",
    "${",
    "\"",
    "'",
    "/*",
    "*/",
    "//",
    "\n",
    "import ",
    "export ",
    "export default ",
    "from ",
    "\"@asciiwall/sdk\"",
    "type ",
    "interface ",
    "const ",
    "let ",
    "var ",
    "function ",
    "return ",
    "if (",
    "else ",
    "for (",
    "while (",
    "do ",
    "switch (",
    "case ",
    "break;",
    "continue;",
    "new ",
    "class ",
    "this",
    "typeof ",
    "as ",
    "as const",
    "satisfies ",
    "async ",
    "await ",
    "yield ",
    "eval(",
    "Function(",
    "globalThis",
    "Math.random()",
    "Date.now()",
    "defineScene(",
    "param.int(",
    "param.number(",
    "param.bool(",
    "param.color(",
    "param.choice(",
    "field(",
    "particles(",
    "overlay(",
    "group(",
    "builtin(",
    "box(",
    "text(",
    "clock(",
    "math.sin(",
    "math.cos(",
    "math.length(",
    "math.smoothstep(",
    "math.clamp(",
    "math.TAU",
    "noise.fbm2(",
    "rand.range(",
    "color.mixOklab(",
    "css.number(\"--reach\")",
    "css.color(\"--ink\")",
    "num(",
    "vec2(",
    "vec3(",
    "c.pos",
    "c.uv",
    "t.seconds",
    "p.rings",
    "s.x",
    "id: \"a\"",
    "layers: [",
    "params",
    "presets: {",
    "state: { x: 0 }",
    "capacity: 20000",
    "default: 1",
    "min: 0",
    "max: 1",
    "label: \"L\"",
    "intensity: 0",
    "fg: ",
    "0",
    "1",
    "0.5",
    "-1",
    "1e9",
    "0x10",
    "1_000",
    "Infinity",
    "NaN",
    "true",
    "false",
    "null",
    "undefined",
    "x",
    "y",
    "_",
    "\u{0}",
    "\u{feff}",
    "\u{1f600}",
    "<",
    ">",
    "+",
    "-",
    "*",
    "/",
    "%",
    "**",
    "&&",
    "||",
    "!",
    "~",
    "<<",
    ">>",
    "|",
    "&",
    "^",
];

/// The layer tree the CSS oracle compiles against: every element kind, nested groups and
/// widgets.
///
/// ```text
/// group#world > field#stars.bg, particles#dust
/// overlay#hud.hud > box#card.label > text#title
///                 > clock#time
/// builtin#sky
/// ```
#[must_use]
pub fn css_tree() -> LayerTree {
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

/// Author parameters visible to the stylesheet: `tint` (colour), `layers` (int), `fade`
/// (number).
#[must_use]
pub fn css_params() -> Vec<ParamDecl> {
    let document = serde_json::json!({
        "params": [
            {"id": "tint", "type": "color", "default": "#ff0000ff", "label": "Tint"},
            {"id": "layers", "type": "int", "default": 2, "min": 0, "max": 8, "label": "Layers"},
            {"id": "fade", "type": "number", "default": 49152, "min": 0, "max": 65536,
             "label": "Fade"}
        ]
    });
    decode_sections(&document).unwrap().unwrap().params.unwrap()
}

fn describe(diagnostics: &[Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(|d| format!("{} {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The CSS oracle.
pub fn check_css(input: &[u8]) {
    if input.len() > MAX_INPUT_BYTES {
        return;
    }
    let Ok(source) = std::str::from_utf8(input) else {
        // The build rejects non-UTF-8 stylesheets before the CSS front end; the pipeline
        // target covers that path.
        return;
    };
    let tree = css_tree();
    let params = css_params();
    let infos: Vec<ParamInfo> = params.iter().map(ParamInfo::from).collect();
    let style = StyleInput {
        tree: &tree,
        params: &infos,
    };
    let first = compile(source, &style);
    let second = compile(source, &style);
    assert_eq!(first, second, "CSS compilation is deterministic");
    match first {
        Ok(compiled) => {
            let program = SceneProgram {
                authoring: None,
                params: Some(params),
                style: Some(compiled.tables.clone()),
                programs: None,
            };
            let mut document = serde_json::Map::new();
            encode::encode_sections(&program, &mut document);
            let value = serde_json::Value::Object(document);
            let decoded = match decode_sections(&value) {
                Ok(Some(decoded)) => decoded,
                Ok(None) => panic!("compiled tables encoded to no sections"),
                Err(error) => panic!("compiled tables fail the canonical decoder: {error}"),
            };
            assert_eq!(
                decoded.style.as_ref(),
                Some(&compiled.tables),
                "compiled tables round-trip canonically"
            );
        }
        Err(diagnostics) => {
            assert!(
                diagnostics.iter().any(Diagnostic::is_error),
                "a failed compilation reports an error: {}",
                describe(&diagnostics)
            );
            assert!(
                !diagnostics
                    .iter()
                    .any(|d| d.message.starts_with("internal")),
                "internal CSS compiler error: {}",
                describe(&diagnostics)
            );
        }
    }
}

fn assert_no_internal_ts_error(diagnostics: &[Diagnostic]) {
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.code == Code::Ts012 && d.message.contains("unexpectedly")),
        "the TypeScript front end panicked: {}",
        describe(diagnostics)
    );
}

/// The TS oracle.
pub fn check_ts(input: &[u8]) {
    if input.len() > MAX_INPUT_BYTES {
        return;
    }
    let limits = TsLimits::DEFAULT;
    let cancel = AtomicBool::new(false);
    let first = check_module_with(input, &limits, &cancel);
    assert_no_internal_ts_error(&first.diagnostics);
    assert!(!first.cancelled, "never cancelled");
    assert_eq!(
        first.module.is_some(),
        !first.has_errors(),
        "a module is produced exactly when there is no error: {}",
        describe(&first.diagnostics)
    );
    assert!(
        first.diagnostics.len() <= limits.max_diagnostics,
        "diagnostics are capped"
    );
    let second = check_module_with(input, &limits, &cancel);
    assert_eq!(
        first.diagnostics, second.diagnostics,
        "TS diagnostics are deterministic"
    );
    assert_eq!(first.module, second.module, "TS lowering is deterministic");
}

/// The package validator as the CLI supplies it to the compiler.
fn engine_validation(scene_json: &[u8]) -> Result<(), EngineRejection> {
    ascii_package::validate_scene_document(scene_json)
        .map(drop)
        .map_err(|error| EngineRejection {
            location: error.location,
            message: error.message,
        })
}

/// A build exactly as `asciiwall build` runs it: default limits and the package validator.
#[must_use]
pub fn build_engine(input: &BuildInput<'_>) -> BuildOutput {
    build_validated(
        input,
        &TsLimits::DEFAULT,
        &AtomicBool::new(false),
        &engine_validation,
    )
}

/// The pipeline oracle. The input is the script, optionally followed by a NUL byte and the
/// stylesheet (see `mutate::split_pipeline`).
pub fn check_pipeline(input: &[u8]) {
    if input.len() > MAX_INPUT_BYTES {
        return;
    }
    let (script, stylesheet) = crate::mutate::split_pipeline(input);
    let build_input = BuildInput {
        script,
        script_name: "src/scene.ts",
        stylesheet,
        stylesheet_name: "src/style.css",
    };
    let first = build_engine(&build_input);
    let diagnostics: Vec<Diagnostic> = first
        .diagnostics
        .iter()
        .map(|d| d.diagnostic.clone())
        .collect();
    assert_no_internal_ts_error(&diagnostics);
    assert!(
        !diagnostics.iter().any(|d| d.code == Code::Ir001),
        "the compiler emitted a document the engine rejects: {}",
        describe(&diagnostics)
    );
    assert!(!first.cancelled, "never cancelled");
    assert_eq!(
        first.build.is_some(),
        !first.has_errors(),
        "a build is produced exactly when there is no error: {}",
        describe(&diagnostics)
    );
    let second = build_engine(&build_input);
    assert_eq!(
        first.diagnostics, second.diagnostics,
        "build diagnostics are deterministic"
    );
    let Some(built) = first.build else {
        return;
    };
    let again = second.build.expect("the second build succeeds too");
    assert_eq!(
        built.scene_json, again.scene_json,
        "builds are byte-identical"
    );
    assert_eq!(
        built.source_map_json, again.source_map_json,
        "source maps are identical"
    );
    assert_eq!(built.report, again.report, "budget reports are identical");

    let validated = match ascii_package::validate_scene_document(built.scene_json.as_bytes()) {
        Ok(validated) => validated,
        Err(error) => panic!(
            "the package validator rejects a compiled scene: {:?} at {}: {}",
            error.kind, error.location, error.message
        ),
    };
    assert!(
        validated.scene.program.is_some(),
        "a compiled scene carries its program sections"
    );
    // The engine's verifier and VM accept every program of the compiled scene.
    crate::scene::verify_and_run(&validated.scene);
}

/// Whether a stylesheet compiles (pool admission for the sweeps).
#[must_use]
pub fn css_accepted(input: &[u8]) -> bool {
    let Ok(source) = std::str::from_utf8(input) else {
        return false;
    };
    let tree = css_tree();
    let infos: Vec<ParamInfo> = css_params().iter().map(ParamInfo::from).collect();
    compile(
        source,
        &StyleInput {
            tree: &tree,
            params: &infos,
        },
    )
    .is_ok()
}

/// Whether a script type-checks and lowers (pool admission for the sweeps).
#[must_use]
pub fn ts_accepted(input: &[u8]) -> bool {
    check_module_with(input, &TsLimits::DEFAULT, &AtomicBool::new(false))
        .module
        .is_some()
}

/// Whether a script and stylesheet build (pool admission for the sweeps).
#[must_use]
pub fn pipeline_accepted(input: &[u8]) -> bool {
    let (script, stylesheet) = crate::mutate::split_pipeline(input);
    build_engine(&BuildInput {
        script,
        script_name: "src/scene.ts",
        stylesheet,
        stylesheet_name: "src/style.css",
    })
    .build
    .is_some()
}
