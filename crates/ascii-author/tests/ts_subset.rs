//! SDK-006 acceptance: the authoring subset fixture table.
//!
//! Every row of the design doc's "Accepted constructs" and "Rejected constructs" tables
//! (`docs/engine/ts-css-authoring.md`) has fixtures here: accepted sources must check with no
//! errors, rejected sources must fail with the expected stable code, and the primary span must
//! cover the expected source text. The ticket's named negative cases, the pathological inputs
//! and the design doc's examples are covered too.

use std::sync::atomic::AtomicBool;

use ascii_author::ts::hir::{ExprKind, HirLayerKind, HirModule, PresetValue, StmtKind};
use ascii_author::ts::types::Ty;
use ascii_author::{
    Code, Diagnostic, SourceFile, TsLimits, TsOutput, check_module, check_module_with,
};
use ascii_program::ir::ParamKind;
use ascii_program::opcodes::Role;

const IMPORTS: &str = r##"import { defineScene, param, field, particles, overlay, builtin, group, math, vec2, vec3, int, num, range, css, color, noise, rand, glyph, type Cell, type Time, type FieldCtx, type Rng, type StepCtx, type DrawCtx, type CellOut, type Params } from "@asciiwall/sdk";
"##;

const PARAMS: &str = r##"const params = {
  speed: param.number({ default: 1, min: 0, max: 4, step: 0.1, label: "Speed" }),
  count: param.int({ default: 4, min: 1, max: 16 }),
  big: param.int({ default: 4, min: 1, max: 1000 }),
  mode: param.choice({ default: "calm", options: ["calm", "warp"] }),
  on: param.bool({ default: true }),
  tint: param.color({ default: "#ffffffff" }),
};
"##;

/// A scene whose single field layer runs the function `fx` defined in `body`.
fn scene(body: &str) -> String {
    format!(
        "{IMPORTS}{PARAMS}{body}\nexport default defineScene({{ id: \"t\", params, layers: [field(\"f\", fx)] }});\n"
    )
}

/// A scene whose field function has the given statements as its body.
fn field_body(statements: &str) -> String {
    scene(&format!(
        "const fx = (c: Cell, t: Time, p: Params<typeof params>, ctx: FieldCtx): CellOut => {{\n{statements}\n}};\n"
    ))
}

fn check(source: &str) -> TsOutput {
    check_module(source.as_bytes())
}

fn render(source: &str, diagnostics: &[Diagnostic]) -> String {
    let file = SourceFile::new("src/scene.ts", source);
    diagnostics
        .iter()
        .map(|d| d.render(&file))
        .collect::<Vec<_>>()
        .join("\n")
}

#[track_caller]
fn accept(source: &str) -> HirModule {
    let out = check(source);
    assert!(
        !out.has_errors(),
        "expected the source to check, got:\n{}\n--- source ---\n{source}",
        render(source, &out.diagnostics)
    );
    out.module.expect("a module without errors")
}

/// Asserts an error with `code` whose primary span covers exactly `snippet`.
#[track_caller]
fn reject(source: &str, code: &str, snippet: &str) {
    let out = check(source);
    assert!(out.module.is_none(), "a rejected source has no module");
    let found = out.diagnostics.iter().any(|d| {
        d.is_error()
            && d.code.as_str() == code
            && source.get(d.primary.span.start as usize..d.primary.span.end as usize)
                == Some(snippet)
    });
    let got: Vec<String> = out
        .diagnostics
        .iter()
        .map(|d| {
            let text = source
                .get(d.primary.span.start as usize..d.primary.span.end as usize)
                .unwrap_or("?");
            format!("{} at `{text}`", d.code.as_str())
        })
        .collect();
    assert!(
        found,
        "expected {code} at `{snippet}`, got {got:#?}\n{}",
        render(source, &out.diagnostics)
    );
}

// ---------------------------------------------------------------------------------------------
// Accepted constructs, one test per design-doc row.

#[test]
fn accepts_modules() {
    // Value and type imports from the SDK, one default export.
    let module = accept(&field_body("return { intensity: 1 };"));
    assert_eq!(module.scene.id.as_str(), "t");
    assert_eq!(module.programs.len(), 1);
    assert_eq!(module.programs[0].role, Role::Field);
    // `import type` declarations work as well as inline `type` specifiers.
    accept(
        "import type { Cell, CellOut } from \"@asciiwall/sdk\";\n\
         import { defineScene, field } from \"@asciiwall/sdk\";\n\
         const fx = (c: Cell): CellOut => ({ intensity: c.uv.x });\n\
         export default defineScene({ id: \"m\", layers: [field(\"f\", fx)] });\n",
    );
}

#[test]
fn accepts_declarations() {
    let module = accept(&scene(
        r##"
interface Pair { a: number; b: number }
type Weights = [number, number, number];
const SCALE = 2;
function twice(x: number): number { return x * SCALE; }
const half = (x: number) => x * 0.5;
const fx = (c: Cell, t: Time): CellOut => {
  let acc = 0;
  const inner = (v: number): number => v + 1;
  function local(v: number): number { return inner(v) * 2; }
  const pair: Pair = { a: twice(c.pos.x), b: half(c.pos.y) };
  const w: Weights = [0.2, 0.3, 0.5];
  acc += pair.a * w[0] + pair.b * w[1] + local(w[2]);
  return { intensity: acc };
};
"##,
    ));
    let text = module.programs[0].to_string();
    assert!(text.contains("inline twice("), "{text}");
    assert!(text.contains("inline local("), "{text}");
    assert!(text.contains("inline inner("), "{text}");
}

#[test]
fn accepts_types() {
    let module = accept(&scene(
        r##"
interface Rec { v: vec2; w: vec3; k: Color; g: Glyph; n: int; on: boolean; xs: [number, int] }
const fx = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  const r: Rec = {
    v: vec2(1, 2), w: vec3(0, 0, 1), k: color.rgb(1, 0.5, 0), g: glyph.ramp(0.5),
    n: c.col + 1, on: p.on, xs: [0.5, 3],
  };
  const calm = p.mode === "calm";
  const n: number = num(r.n) + r.xs[0] + num(r.xs[1]);
  return { intensity: calm ? n : 0, fg: r.k, glyph: r.g };
};
"##,
    ));
    let program = &module.programs[0];
    let local_types: Vec<String> = program
        .locals
        .iter()
        .map(|l| format!("{}: {}", l.name, l.ty))
        .collect();
    assert!(
        local_types.contains(&"calm: boolean".to_owned()),
        "{local_types:?}"
    );
    assert!(
        local_types.contains(&"n: number".to_owned()),
        "{local_types:?}"
    );
    assert!(program.param_reads.contains("on") && program.param_reads.contains("mode"));
}

#[test]
fn accepts_expressions() {
    accept(&scene(
        r##"
interface S { a: number; b: number }
function mk(a: number): S { return { a, b: a * 2 }; }
const fx = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  const base = mk(c.uv.x);
  const more = { ...base, b: base.b - 1 };
  const v = (more.a + more.b * 2 - 1) / 3 % 1;
  const w = c.pos * 0.5 + vec2(1, 0) - c.uv;
  const ok = v > 0 && v <= 1 || !(w.x >= 0.5) || c.col != 3;
  const pick = ok ? math.max(v, 0.1) : math.min(math.length(w), 1);
  const n = noise.fbm2(w, 4) + noise.simplex3(vec3(w.x, w.y, t.seconds)) + num(rand.hash(c.col + c.row));
  return { intensity: pick * n, fg: color.mix(color.hex("#102030"), p.tint, 0.5) };
};
"##,
    ));
}

#[test]
fn accepts_loops() {
    let module = accept(&field_body(
        r##"
  const N = 4;
  let acc = 0;
  for (let i = 0; i < 8; i++) { acc += 0.01; }
  for (let i = 1; i <= N; i += 1) { acc += 0.01; }
  for (const i of range(N)) {
    for (const j of range(4)) {
      for (let k = 0; k < p.count; k++) { acc += num(i + j + k) * 0.001; }
    }
  }
  return { intensity: acc };
"##,
    ));
    let program = &module.programs[0];
    assert_eq!(program.loop_nesting, 3);
    assert_eq!(program.trip_product, 4 * 4 * 16);
    // `p.count` bounds the loop at run time; its declared max fixed the trip count.
    let text = program.to_string();
    assert!(text.contains("x16 while < param.count"), "{text}");
    assert!(text.contains("from 1 x4"), "{text}");
}

#[test]
fn accepts_control_flow() {
    let module = accept(&field_body(
        r##"
  let acc = 0;
  for (let i = 0; i < 10; i++) {
    if (i == 2) continue;
    if (i > 7) { break; } else if (i == 5) { acc += 0.5; } else { acc += 0.01; }
  }
  if (c.uv.x < 0.1) return { intensity: 0 };
  return { intensity: acc };
"##,
    ));
    let body = &module.programs[0].body;
    assert!(
        body.stmts
            .iter()
            .any(|s| matches!(s.kind, StmtKind::Loop { trip: 10, .. }))
    );
}

#[test]
fn accepts_strings_in_declarations() {
    let module = accept(&scene(
        r##"
const fx = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  return { intensity: css.number("--glow") * css.length("--size"), fg: color.hex("#7fe0c0") };
};
"##,
    ));
    let program = &module.programs[0];
    let names: Vec<String> = program
        .css_reads
        .iter()
        .map(|(n, _)| n.to_string())
        .collect();
    assert_eq!(names, ["--glow", "--size"]);
    let label = &module.scene.param("speed").unwrap().decl.label;
    assert_eq!(label.as_str(), "Speed");
}

// ---------------------------------------------------------------------------------------------
// Rejected constructs, one test per design-doc row.

#[test]
fn rejects_ts001_module_loading() {
    reject(
        &format!("import fs from 'fs';\n{}", field_body("return {};")),
        "SDK-TS001",
        "'fs'",
    );
    reject(
        &field_body("const m = require(\"m\");\nreturn {};"),
        "SDK-TS001",
        "require",
    );
    reject(
        &field_body("const m = import(\"m\");\nreturn {};"),
        "SDK-TS001",
        "import(\"m\")",
    );
    reject(
        &format!(
            "import {{ x }} from \"./local\";\n{}",
            field_body("return {};")
        ),
        "SDK-TS001",
        "\"./local\"",
    );
}

#[test]
fn rejects_ts002_globals() {
    reject(
        &field_body("const g = globalThis;\nreturn {};"),
        "SDK-TS002",
        "globalThis",
    );
    reject(
        &field_body("return { intensity: Math.random() };"),
        "SDK-TS002",
        "Math",
    );
    reject(
        &field_body("const now = Date.now();\nreturn {};"),
        "SDK-TS002",
        "Date",
    );
    reject(
        &field_body("console.log(1);\nreturn {};"),
        "SDK-TS002",
        "console",
    );
    reject(
        &field_body("setTimeout(fx, 1);\nreturn {};"),
        "SDK-TS002",
        "setTimeout",
    );
}

#[test]
fn rejects_ts003_dynamic_code_and_objects() {
    reject(&field_body("eval(\"1\");\nreturn {};"), "SDK-TS003", "eval");
    reject(
        &field_body("const f = Function(\"return 1\");\nreturn {};"),
        "SDK-TS003",
        "Function",
    );
    reject(
        &field_body("const v = new vec2(1, 2);\nreturn {};"),
        "SDK-TS003",
        "new vec2(1, 2)",
    );
    reject(
        &scene("class A {}\nconst fx = (c: Cell): CellOut => ({});"),
        "SDK-TS003",
        "class A {}",
    );
    reject(
        &scene("function fx(this: Cell): CellOut { return {}; }"),
        "SDK-TS003",
        "this: Cell",
    );
    reject(
        &field_body("const k = c.pos.__proto__;\nreturn {};"),
        "SDK-TS003",
        "__proto__",
    );
}

#[test]
fn rejects_ts004_unbounded_iteration() {
    reject(
        &field_body("while (true) {}\nreturn {};"),
        "SDK-TS004",
        "while (true) {}",
    );
    reject(
        &field_body("do {} while (false);\nreturn {};"),
        "SDK-TS004",
        "do {} while (false);",
    );
    reject(
        &field_body("for (const k in c) {}\nreturn {};"),
        "SDK-TS004",
        "for (const k in c) {}",
    );
    reject(
        &field_body("for (const v of [1, 2]) {}\nreturn {};"),
        "SDK-TS004",
        "[1, 2]",
    );
    reject(
        &field_body("outer: for (let i = 0; i < 2; i++) {}\nreturn {};"),
        "SDK-TS004",
        "outer",
    );
}

#[test]
fn rejects_ts005_loop_bounds() {
    // The ticket's case: a loop bounded by a parameter that has no declared `int` maximum.
    reject(
        &field_body("for (let i = 0; i < p.speed; i++) {}\nreturn {};"),
        "SDK-TS005",
        "p.speed",
    );
    reject(
        &field_body("for (let i = 0; i < c.cols; i++) {}\nreturn {};"),
        "SDK-TS005",
        "c.cols",
    );
    reject(
        &field_body("let n = 3;\nfor (let i = 0; i < n; i++) {}\nreturn {};"),
        "SDK-TS005",
        "n",
    );
    reject(
        &field_body("for (const i of range(257)) {}\nreturn {};"),
        "SDK-TS005",
        "257",
    );
    reject(
        &field_body("for (let i = 0; i < p.big; i++) {}\nreturn {};"),
        "SDK-TS005",
        "p.big",
    );
    reject(
        &field_body("for (let i = 0; i < 4; i += 2) {}\nreturn {};"),
        "SDK-TS005",
        "i += 2",
    );
    reject(
        &field_body("for (let i = 0; i < 4; i++) { i = 3; }\nreturn {};"),
        "SDK-TS005",
        "i",
    );
    let deep = "for (const a of range(2)) { for (const b of range(2)) { for (const c2 of range(2)) { for (const d of range(2)) {} } } }";
    reject(
        &field_body(&format!("{deep}\nreturn {{}};")),
        "SDK-TS005",
        "for (const d of range(2)) {}",
    );
    let product = "for (const a of range(16)) { for (const b of range(17)) {} }";
    reject(
        &field_body(&format!("{product}\nreturn {{}};")),
        "SDK-TS005",
        "for (const b of range(17)) {}",
    );
    // Nesting is counted across inlined helpers.
    reject(
        &scene(
            "function inner(): number { let s = 0; for (const i of range(16)) { s += 1; } return s; }\n\
             const fx = (c: Cell): CellOut => { let s = 0; for (const i of range(32)) { s += inner(); } return { intensity: s }; };",
        ),
        "SDK-TS005",
        "for (const i of range(16)) { s += 1; }",
    );
}

#[test]
fn rejects_ts006_recursion() {
    // Recursion through two helpers.
    reject(
        &scene(
            "function a(x: number): number { return x <= 0 ? 0 : b(x - 1); }\n\
             function b(x: number): number { return a(x); }\n\
             const fx = (c: Cell): CellOut => ({ intensity: a(c.uv.x) });",
        ),
        "SDK-TS006",
        "b(x - 1)",
    );
    reject(
        &scene(
            "const f = (x: number): number => f(x);\nconst fx = (c: Cell): CellOut => ({ intensity: f(1) });",
        ),
        "SDK-TS006",
        "f(x)",
    );
}

#[test]
fn rejects_ts007_scheduling() {
    reject(
        &scene("async function fx(c: Cell) { return {}; }"),
        "SDK-TS007",
        "async function fx(c: Cell) { return {}; }",
    );
    reject(
        &scene("function* fx(c: Cell) { yield 1; }"),
        "SDK-TS007",
        "function* fx(c: Cell) { yield 1; }",
    );
    reject(
        &field_body("const v = Promise;\nreturn {};"),
        "SDK-TS002",
        "Promise",
    );
}

#[test]
fn rejects_ts008_exceptions_and_reflection() {
    reject(
        &field_body("try { } catch (e) { }\nreturn {};"),
        "SDK-TS008",
        "try { } catch (e) { }",
    );
    reject(&field_body("throw 1;"), "SDK-TS008", "throw 1;");
    reject(
        &field_body("const k = typeof c;\nreturn {};"),
        "SDK-TS008",
        "typeof c",
    );
    reject(
        &field_body("const k = \"pos\" in c;\nreturn {};"),
        "SDK-TS008",
        "\"pos\" in c",
    );
    reject(
        &field_body("const r = { get v() { return 1; } };\nreturn {};"),
        "SDK-TS008",
        "get v() { return 1; }",
    );
}

#[test]
fn rejects_ts009_dynamic_memory() {
    reject(
        &field_body("const key = \"pos\";\nconst v = c[key];\nreturn {};"),
        "SDK-TS009",
        "key",
    );
    reject(
        &scene("const fx = (c: Cell, t: Time, xs: number[]): CellOut => ({});"),
        "SDK-TS009",
        "number[]",
    );
    reject(
        &field_body("const xs = [1, 2];\nconst v = math.max(...xs);\nreturn {};"),
        "SDK-TS009",
        "...xs",
    );
    // Tuples may be indexed by loop counters, but not by other runtime values.
    reject(
        &field_body("const xs = [1, 2];\nconst v = xs[c.col];\nreturn {};"),
        "SDK-TS009",
        "c.col",
    );
}

#[test]
fn rejects_ts010_impure_functions() {
    reject(
        &field_body("let n = 0;\nconst bump = () => { n += 1; };\nreturn {};"),
        "SDK-TS010",
        "n += 1",
    );
    reject(
        &field_body("const r = { f: () => 1 };\nreturn {};"),
        "SDK-TS010",
        "() => 1",
    );
    reject(
        &scene("let counter = 0;\nconst fx = (c: Cell): CellOut => ({});"),
        "SDK-TS010",
        "let counter = 0;",
    );
}

#[test]
fn rejects_ts011_runtime_strings() {
    reject(
        &field_body("const s = \"a\" + \"b\";\nreturn {};"),
        "SDK-TS011",
        "\"a\"",
    );
    reject(
        &field_body("const s = `x${c.col}`;\nreturn {};"),
        "SDK-TS011",
        "`x${c.col}`",
    );
    reject(
        &field_body("const r = /a+/;\nreturn {};"),
        "SDK-TS011",
        "/a+/",
    );
}

#[test]
fn rejects_ty001_int_number_mixing() {
    reject(
        &field_body("const v = c.col + 0.5;\nreturn {};"),
        "SDK-TY001",
        "c.col + 0.5",
    );
    reject(
        &field_body("const n: int = c.uv.x;\nreturn {};"),
        "SDK-TY001",
        "c.uv.x",
    );
    reject(
        &field_body("for (let i = 0; i < 4; i++) { const v = i * 0.5; }\nreturn {};"),
        "SDK-TY001",
        "i * 0.5",
    );
}

#[test]
fn rejects_ty002_literal_range() {
    reject(
        &field_body("return { intensity: 40000 };"),
        "SDK-TY002",
        "40000",
    );
    reject(
        &field_body("return { intensity: -32769 };"),
        "SDK-TY002",
        "32769",
    );
    reject(
        &field_body("const n: int = 3000000000;\nreturn {};"),
        "SDK-TY002",
        "3000000000",
    );
}

// ---------------------------------------------------------------------------------------------
// Other codes.

#[test]
fn sdk_strings_require_unicode_scalars() {
    for value in [r#""\uD800""#, r"`\uDC00`"] {
        let source = scene("const fx = (_c: Cell): CellOut => ({ intensity: 1 });")
            .replace(r#""Speed""#, value);
        reject(&source, "SDK-TS013", value);
    }

    let source = scene("const fx = (_c: Cell): CellOut => ({ intensity: 1 });")
        .replace(r#""Speed""#, r#""\uD83D\uDE00""#);
    accept(&source);
}

#[test]
fn rejects_other_codes() {
    // SDK-TS000: syntax errors from oxc.
    reject(&field_body("return { intensity: };"), "SDK-TS000", "}");
    // SDK-TS013: outside the subset without a more specific code.
    reject(
        &field_body("switch (c.col) { default: }\nreturn {};"),
        "SDK-TS013",
        "switch (c.col) { default: }",
    );
    reject(
        &field_body("var v = 1;\nreturn {};"),
        "SDK-TS013",
        "var v = 1;",
    );
    // SDK-TY003: type mismatch.
    reject(&field_body("return { fg: 1 };"), "SDK-TY003", "{ fg: 1 }");
    reject(
        &field_body("if (c.uv.x) {}\nreturn {};"),
        "SDK-TY003",
        "c.uv.x",
    );
    // SDK-TY004: unknown names and members.
    reject(
        &field_body("return { intensity: math.sine(1) };"),
        "SDK-TY004",
        "sine",
    );
    reject(
        &field_body("return { intensity: p.sped };"),
        "SDK-TY004",
        "sped",
    );
    reject(
        &field_body("return { intensity: p.mode === \"fast\" ? 1 : 0 };"),
        "SDK-TY004",
        "\"fast\"",
    );
    // SDK-TY005: arity.
    reject(
        &field_body("return { intensity: math.sin(1, 2) };"),
        "SDK-TY005",
        "math.sin(1, 2)",
    );
    // SDK-TY006: unsupported annotation.
    reject(
        &field_body("const v: string = 1;\nreturn {};"),
        "SDK-TS011",
        "string",
    );
    reject(
        &field_body("const v: number | boolean = 1;\nreturn {};"),
        "SDK-TY006",
        "number | boolean",
    );
    // SDK-TY007: not a compile-time constant.
    reject(
        &field_body("return { intensity: noise.fbm2(c.pos, c.col) };"),
        "SDK-TY007",
        "c.col",
    );
    // SDK-TY008: missing return.
    reject(
        &field_body("if (c.uv.x > 0) return {};"),
        "SDK-TY008",
        "(c: Cell, t: Time, p: Params<typeof params>, ctx: FieldCtx): CellOut => {\nif (c.uv.x > 0) return {};\n}",
    );
}

#[test]
fn rejects_bad_declarations() {
    reject(
        &format!(
            "{IMPORTS}const fx = (c: Cell): CellOut => ({{}});\nexport default defineScene({{ id: \"Bad Id\", layers: [field(\"f\", fx)] }});\n"
        ),
        "SDK-TY003",
        "\"Bad Id\"",
    );
    reject(
        &format!(
            "{IMPORTS}const params = {{ n: param.int({{ default: 50, min: 0, max: 10 }}) }};\nconst fx = (c: Cell): CellOut => ({{}});\nexport default defineScene({{ id: \"t\", params, layers: [field(\"f\", fx)] }});\n"
        ),
        "SDK-TY003",
        "50",
    );
    reject(
        &format!(
            "{IMPORTS}const fx = (c: Cell): CellOut => ({{}});\nexport default defineScene({{ id: \"t\", layer: [field(\"f\", fx)] }});\n"
        ),
        "SDK-TY004",
        "layer",
    );
    reject(
        &format!("{IMPORTS}const fx = (c: Cell): CellOut => ({{}});\nexport default fx;\n"),
        "SDK-TS013",
        "fx",
    );
}

// ---------------------------------------------------------------------------------------------
// The ticket's named negative cases.

#[test]
fn ticket_negative_cases() {
    reject(
        &format!("import fs from 'fs';\n{}", field_body("return {};")),
        "SDK-TS001",
        "'fs'",
    );
    reject(
        &field_body("const g = globalThis;\nreturn {};"),
        "SDK-TS002",
        "globalThis",
    );
    reject(
        &field_body("return { intensity: Math.random() };"),
        "SDK-TS002",
        "Math",
    );
    reject(
        &field_body("const now = Date.now();\nreturn {};"),
        "SDK-TS002",
        "Date",
    );
    reject(
        &field_body("while (true) {}\nreturn {};"),
        "SDK-TS004",
        "while (true) {}",
    );
    reject(
        &field_body("for (let i = 0; i < p.speed; i++) {}\nreturn {};"),
        "SDK-TS005",
        "p.speed",
    );
    reject(
        &scene(
            "function a(x: number): number { return b(x); }\nfunction b(x: number): number { return a(x); }\n\
             const fx = (c: Cell): CellOut => ({ intensity: a(1) });",
        ),
        "SDK-TS006",
        "b(x)",
    );
    reject(
        &field_body("const key = \"x\";\nconst v = c.pos[key];\nreturn {};"),
        "SDK-TS009",
        "key",
    );
    reject(
        &field_body("try { } catch { }\nreturn {};"),
        "SDK-TS008",
        "try { } catch { }",
    );
    // Non-ASCII identifiers.
    reject(
        &field_body("const café = 1;\nreturn {};"),
        "SDK-TS013",
        "café",
    );
}

#[test]
fn bom_and_crlf_keep_exact_positions() {
    let plain = field_body("const v = c.col + 0.5;\nreturn {};");
    let crlf = plain.replace('\n', "\r\n");
    let bom = format!("\u{feff}{plain}");
    for source in [&plain, &crlf, &bom] {
        let out = check(source);
        let error = out
            .diagnostics
            .iter()
            .find(|d| d.code == Code::Ty001)
            .expect("TY001");
        let span = error.primary.span;
        assert_eq!(
            &source[span.start as usize..span.end as usize],
            "c.col + 0.5"
        );
        let file = SourceFile::new("src/scene.ts", source);
        let position = file.position(span.start);
        // Line 11 of every variant, column 11 (BOM excluded from columns).
        assert_eq!(
            (position.line, position.column),
            (11, 11),
            "{}",
            render(source, &out.diagnostics)
        );
    }
    // Accepted sources stay accepted with CRLF and a BOM.
    let ok = field_body("return { intensity: 1 };");
    accept(&ok.replace('\n', "\r\n"));
    accept(&format!("\u{feff}{ok}"));
}

// ---------------------------------------------------------------------------------------------
// Pathological inputs fail cleanly: a diagnostic, never a panic or a stack overflow.

#[test]
fn pathological_inputs_fail_cleanly() {
    // 10k-deep parentheses.
    let deep = format!("{}1{}", "(".repeat(10_000), ")".repeat(10_000));
    reject(
        &field_body(&format!("return {{ intensity: {deep} }};")),
        "SDK-TS012",
        "(",
    );
    // Deep unary, array, object, ternary, block, else-if and type nesting.
    for body in [
        format!("const v = {}1;\nreturn {{}};", "-".repeat(10_000)),
        format!(
            "const v = {}1{};\nreturn {{}};",
            "[".repeat(10_000),
            "]".repeat(10_000)
        ),
        format!(
            "const v = {}{};\nreturn {{}};",
            "{a:".repeat(10_000),
            "}".repeat(10_000)
        ),
        format!(
            "const v = {}1;\nreturn {{}};",
            "c.uv.x ? 1 : ".repeat(10_000)
        ),
        format!("{}{}\nreturn {{}};", "{".repeat(10_000), "}".repeat(10_000)),
        format!(
            "if (true) {{}} {}\nreturn {{}};",
            "else if (true) {} ".repeat(10_000)
        ),
        format!(
            "const v: {}number{} = 1;\nreturn {{}};",
            "[".repeat(5_000),
            "]".repeat(5_000)
        ),
        format!(
            "const v = {}1{};\nreturn {{}};",
            "vec2(".repeat(10_000),
            ", 1)".repeat(10_000)
        ),
    ] {
        let source = field_body(&body);
        let out = check(&source);
        assert!(out.module.is_none());
        assert!(
            out.diagnostics.iter().any(|d| d.code == Code::Ts012),
            "expected SDK-TS012 for {}...: {}",
            &body[..40.min(body.len())],
            render(&source, &out.diagnostics)
        );
    }
    // Moderately deep nesting passes the pre-parse scan but not the exact AST depth limit.
    let medium = format!("{}1{}", "(".repeat(300), ")".repeat(300));
    let out = check(&field_body(&format!("return {{ intensity: {medium} }};")));
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == Code::Ts012 && d.message.contains("256")),
        "{:?}",
        out.diagnostics
    );
    // Long binary chains are flat in source but deep in the AST.
    let chain = format!("const v = 1{};\nreturn {{}};", " + 1".repeat(20_000));
    let out = check(&field_body(&chain));
    assert!(
        out.diagnostics.iter().any(|d| d.code == Code::Ts012),
        "{:?}",
        out.diagnostics.first()
    );
    // Huge literals.
    let huge_number = format!("return {{ intensity: 1{} }};", "0".repeat(100));
    let out = check(&field_body(&huge_number));
    assert!(out.diagnostics.iter().any(|d| d.code == Code::Ts012));
    let huge_string = format!("const s = \"{}\";\nreturn {{}};", "a".repeat(5_000));
    let out = check(&field_body(&huge_string));
    assert!(out.diagnostics.iter().any(|d| d.code == Code::Ts012));
    let huge_ident = format!("const {} = 1;\nreturn {{}};", "a".repeat(300));
    let out = check(&field_body(&huge_ident));
    assert!(out.diagnostics.iter().any(|d| d.code == Code::Ts012));
    // 512 KiB + 1 bytes: rejected before parsing, at offset 0.
    let mut big = field_body("return {};").into_bytes();
    big.resize(512 * 1024 + 1, b' ');
    let out = check_module(&big);
    assert_eq!(out.diagnostics.len(), 1);
    assert_eq!(out.diagnostics[0].code, Code::Ts012);
    // Exactly 512 KiB of valid source is accepted.
    let mut limit = field_body("return {};").into_bytes();
    limit.resize(512 * 1024, b' ');
    assert!(!check_module(&limit).has_errors());
    // Invalid UTF-8.
    let out = check_module(b"const a = \"\xff\";");
    assert_eq!(out.diagnostics[0].code, Code::Ts012);
    assert_eq!(out.diagnostics[0].primary.span.start, 11);
    // Many errors are capped.
    let many = (0..500)
        .map(|i| format!("const v{i} = Math;"))
        .collect::<Vec<_>>()
        .join("\n");
    let out = check(&field_body(&format!("{many}\nreturn {{}};")));
    assert_eq!(out.diagnostics.len(), TsLimits::DEFAULT.max_diagnostics);
    // Inlining blow-up is bounded by the program node limit.
    let mut helpers = String::from("function h0(x: number): number { return x + 1; }\n");
    for i in 1..24 {
        helpers.push_str(&format!(
            "function h{i}(x: number): number {{ return h{p}(x) + h{p}(x); }}\n",
            p = i - 1
        ));
    }
    helpers.push_str("const fx = (c: Cell): CellOut => ({ intensity: h23(1) });");
    let out = check(&scene(&helpers));
    assert!(
        out.diagnostics.iter().any(|d| d.code == Code::Ts012),
        "{:?}",
        out.diagnostics.first()
    );
}

#[test]
fn cancellation_stops_the_run() {
    let cancel = AtomicBool::new(true);
    let out = check_module_with(
        field_body("return {};").as_bytes(),
        &TsLimits::DEFAULT,
        &cancel,
    );
    assert!(out.cancelled);
    assert!(out.module.is_none());
}

// ---------------------------------------------------------------------------------------------
// Diagnostics shape and HIR content.

#[test]
fn diagnostics_render_with_spans_notes_and_help() {
    let source = scene(
        "function a(x: number): number { return b(x); }\nfunction b(x: number): number { return a(x); }\n\
         const fx = (c: Cell): CellOut => ({ intensity: a(1) });",
    );
    let out = check(&source);
    let error = out
        .diagnostics
        .iter()
        .find(|d| d.code == Code::Ts006)
        .expect("TS006");
    assert!(
        !error.notes.is_empty() || !error.secondary.is_empty(),
        "{error:?}"
    );
    let text = render(&source, std::slice::from_ref(error));
    assert!(text.starts_with("error[SDK-TS006]"), "{text}");
    assert!(text.contains("--> src/scene.ts:"), "{text}");
    let json = error.to_json(&SourceFile::new("src/scene.ts", &source));
    assert_eq!(json["code"], "SDK-TS006");

    let source = field_body("const v = c.col + 0.5;\nreturn {};");
    let out = check(&source);
    let error = out
        .diagnostics
        .iter()
        .find(|d| d.code == Code::Ty001)
        .unwrap();
    assert_eq!(
        error.secondary.len(),
        2,
        "int and number operands are labelled"
    );
    assert!(error.help.as_deref().unwrap_or_default().contains("num("));
}

#[test]
fn starfield_example_checks_and_lowers() {
    let source = r##"import { defineScene, param, particles, css, math, vec2, type Rng, type StepCtx, type DrawCtx } from "@asciiwall/sdk";

const params = {
  count: param.int({ default: 500, min: 1, max: 20000, label: "Stars", group: "Field" }),
  speed: param.number({ default: 0.5, min: 0, max: 10, step: 0.1, label: "Speed", group: "Motion" }),
  depth: param.number({ default: 20, min: 0.1, max: 100, step: 0.1, label: "Depth", group: "Field" }),
  color: param.color({ default: "#d8e8ffff", label: "Star colour", group: "Look" }),
};

interface Star { x: number; y: number; z: number }

const NEAR = 0.1;

function spawn(_slot: int, rng: Rng, p: typeof params.$values): Star {
  return { x: rng.range(-1, 1), y: rng.range(-1, 1), z: rng.range(NEAR, p.depth) };
}

function project(s: Star, ctx: StepCtx | DrawCtx): vec2 {
  const k = 1 / s.z;
  return vec2(s.x * k + ctx.pointer.x * 0.04 * k, s.y * k + ctx.pointer.y * 0.04 * k);
}

function update(s: Star, ctx: StepCtx, p: typeof params.$values): Star | null {
  const z = s.z - p.speed * css.number("--warp") * ctx.dt;
  const next = { x: s.x, y: s.y, z };
  if (z <= NEAR) return null;
  return next;
}

function draw(s: Star, ctx: DrawCtx, p: typeof params.$values) {
  return { pos: project(s, ctx), intensity: math.clamp(1 - s.z / p.depth, 0, 1) };
}

export default defineScene({
  id: "starfield-ts",
  params,
  presets: {
    ambient: { count: 500, speed: 0.5, depth: 20, color: "#d8e8ffff" },
    warp: { count: 2000, speed: 3, depth: 50, color: "#ffffffff" },
    still: { count: 500, speed: 0, depth: 20, color: "#d8e8ffff" },
  },
  layers: [
    particles<Star>("stars", { capacity: 20000, active: (p) => p.count, emit: { perStepMax: 256 }, spawn, update, draw }),
  ],
});
"##;
    let module = accept(source);
    let scene = &module.scene;
    assert_eq!(scene.id.as_str(), "starfield-ts");
    assert_eq!(scene.params.len(), 4);
    match &scene.param("depth").unwrap().decl.kind {
        ParamKind::Number {
            default,
            min,
            max,
            step,
        } => {
            assert_eq!(
                (*default, *min, *max, *step),
                (20 << 16, 6554, 100 << 16, Some(6554))
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(scene.presets.len(), 3);
    assert!(
        scene.presets[1]
            .values
            .contains(&("speed".parse_ident(), PresetValue::Number(3 << 16)))
    );
    let HirLayerKind::Particles(particles) = &scene.layers[0].kind else {
        panic!("particles")
    };
    assert_eq!(particles.capacity, 20_000);
    assert_eq!(particles.emit_per_step_max, 256);
    assert_eq!(
        particles.active_param.as_ref().map(|p| p.as_str()),
        Some("count")
    );
    let fields: Vec<&str> = particles
        .state
        .fields
        .iter()
        .map(|(n, _)| n.as_str())
        .collect();
    assert_eq!(fields, ["x", "y", "z"]);
    let roles: Vec<Role> = module.programs.iter().map(|p| p.role).collect();
    assert_eq!(
        roles,
        [
            Role::ParticleSpawn,
            Role::ParticleUpdate,
            Role::ParticleDraw
        ]
    );
    // The draw program reads the pointer through the inlined `project` helper.
    let draw = module.program(particles.draw).unwrap();
    assert_eq!(draw.capabilities.len(), 1);
    assert!(matches!(draw.result, Ty::Record(_)));
    // The update program may recycle.
    let update = module.program(particles.update).unwrap();
    assert!(matches!(update.result, Ty::Nullable(_)));
    assert!(update.to_string().contains("return null"));
    assert!(
        update
            .css_reads
            .iter()
            .any(|(name, _)| name.as_str() == "--warp")
    );
    // No call in any program targets an author function: helpers are inlined.
    for program in &module.programs {
        assert!(!program.to_string().contains("call project"));
    }
}

#[test]
fn aurora_example_checks_with_every_layer_kind() {
    let source = r##"import { defineScene, param, field, overlay, builtin, group, math, css, color, type Cell, type Time, type Params, type CellOut } from "@asciiwall/sdk";

const params = {
  speed: param.number({ default: 1, min: 0, max: 4, step: 0.1, label: "Speed", group: "Motion" }),
  tint: param.color({ default: "#7fe0c0ff", label: "Tint" }),
};

const aurora = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  const band = math.sin(c.pos.x * 3 + t.cycle(20) * math.TAU) * 0.15;
  const v = math.smoothstep(0.25, 0, math.abs(c.pos.y - band)) * css.number("--glow");
  return { intensity: v, fg: color.mix(css.color("--base"), p.tint, v) };
};

export default defineScene({
  id: "aurora",
  params,
  layers: [
    builtin("sky", "noise-field", { scale: 0.4, speed: 0.2, color: "#10203aff" }),
    group("main", [field("aurora", aurora, { class: ["glow"] })]),
    overlay("hud", (o) => o.box({ class: ["corner"] }, [o.clock({ format: "HH:mm" }), o.text("hi")])),
  ],
});
"##;
    let module = accept(source);
    let layers = &module.scene.layers;
    assert_eq!(layers.len(), 3);
    assert!(
        matches!(&layers[0].kind, HirLayerKind::Builtin { kind, params } if kind.as_str() == "noise-field" && params.len() == 3)
    );
    let HirLayerKind::Group { layers: inner } = &layers[1].kind else {
        panic!("group")
    };
    assert_eq!(inner[0].classes[0].as_str(), "glow");
    let HirLayerKind::Overlay { widgets } = &layers[2].kind else {
        panic!("overlay")
    };
    assert_eq!(widgets.len(), 3);
    assert_eq!(widgets[1].format, Some("HH:mm"));
    assert_eq!(widgets[2].parent, Some(0));
    // `math.TAU` folds to its Q16.16 constant.
    let program = &module.programs[0];
    let text = program.to_string();
    assert!(text.contains("6.28319fx"), "{text}");
    assert!(matches!(
        &program.body.stmts.last().unwrap().kind,
        StmtKind::Return(Some(expr)) if matches!(expr.kind, ExprKind::Record(_))
    ));
}

trait ParseIdent {
    fn parse_ident(&self) -> ascii_program::ir::Ident;
}

impl ParseIdent for &str {
    fn parse_ident(&self) -> ascii_program::ir::Ident {
        ascii_program::ir::Ident::new(self).unwrap()
    }
}

/// SDK-005: over-limit overlay widget trees are rejected at compile time (65 widgets, 9 levels,
/// 64 levels), and the limits themselves are accepted.
#[test]
fn overlay_widget_trees_over_the_limits_are_rejected() {
    let overlay = |tree: &str| {
        format!(
            "{IMPORTS}{PARAMS}export default defineScene({{ id: \"t\", params, layers: [overlay(\"hud\", (o) => {tree})] }});\n"
        )
    };
    let flat = |count: usize| {
        let texts = vec!["o.text(\"x\")"; count].join(", ");
        format!("o.box({{}}, [{texts}])")
    };
    let nested = |depth: usize| {
        let mut tree = String::from("o.text(\"x\")");
        for _ in 1..depth {
            tree = format!("o.box({{}}, [{tree}])");
        }
        tree
    };
    accept(&overlay(&flat(63)));
    accept(&overlay(&nested(8)));
    for source in [
        overlay(&flat(64)),
        overlay(&nested(9)),
        overlay(&nested(64)),
    ] {
        let out = check(&source);
        assert!(out.module.is_none());
        assert!(
            out.diagnostics.iter().any(|d| d.code == Code::Ts012),
            "{}",
            render(&source, &out.diagnostics)
        );
    }
}
