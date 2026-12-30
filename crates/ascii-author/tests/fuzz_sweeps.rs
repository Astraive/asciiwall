//! SDK-012: stable, deterministic mutation sweeps of the CSS and TypeScript front ends and the
//! whole build pipeline.
//!
//! These run the same oracles as the `author_css`, `author_ts` and `author_pipeline` cargo-fuzz
//! targets (`fuzz/harness/`), on every committed seed of `fuzz/corpus/<target>/` and then on a
//! fixed budget of mutated inputs from a fixed RNG seed. Set `ASCIIWALL_FUZZ_ITERATIONS` for a
//! longer local run. A failure prints a minimised reproducer.

#[path = "../../../fuzz/harness/corpus.rs"]
mod corpus;
#[path = "../../../fuzz/harness/frontends.rs"]
mod frontends;
#[path = "../../../fuzz/harness/mutate.rs"]
mod mutate;
#[path = "../../../fuzz/harness/program.rs"]
mod program;
#[path = "../../../fuzz/harness/scene.rs"]
mod scene;

use mutate::{Sweep, SweepStats, iterations, run};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

/// Prints the sweep's statistics and fails a vacuous sweep: when no mutated input gets past
/// the front end, only the rejection paths were exercised.
fn report(name: &str, stats: SweepStats) {
    stats.report(name);
    assert!(stats.kept > 0, "{name}: no mutated input was accepted");
}

#[test]
fn css_front_end_sweep() {
    let stats = run(
        &Sweep {
            max_len: 16 * 1024,
            keep: Some(&frontends::css_accepted),
            ..Sweep::new(
                "author_css",
                corpus::load(MANIFEST, "author_css"),
                frontends::CSS_DICT,
                iterations(10_000),
            )
        },
        &frontends::check_css,
    );
    report("author_css", stats);
}

#[test]
fn ts_front_end_sweep() {
    let stats = run(
        &Sweep {
            max_len: 16 * 1024,
            keep: Some(&frontends::ts_accepted),
            ..Sweep::new(
                "author_ts",
                corpus::load(MANIFEST, "author_ts"),
                frontends::TS_DICT,
                iterations(5_000),
            )
        },
        &frontends::check_ts,
    );
    report("author_ts", stats);
}

#[test]
fn build_pipeline_sweep() {
    let mut dict: Vec<&str> = frontends::TS_DICT.to_vec();
    dict.extend_from_slice(frontends::CSS_DICT);
    let stats = run(
        &Sweep {
            max_len: 32 * 1024,
            keep: Some(&frontends::pipeline_accepted),
            ..Sweep::new(
                "author_pipeline",
                corpus::load(MANIFEST, "author_pipeline"),
                &dict,
                iterations(3_000),
            )
        },
        &frontends::check_pipeline,
    );
    report("author_pipeline", stats);
}

/// Inputs at and around the caps the issue names: invalid UTF-8, NUL bytes, deeply nested
/// `calc()`/`var()`/blocks and an input at the target size cap.
#[test]
fn edge_inputs() {
    let deep = |open: &str, close: &str, depth: usize| -> Vec<u8> {
        let mut out = String::from(":root { --warp: ");
        out.push_str(&open.repeat(depth));
        out.push('1');
        out.push_str(&close.repeat(depth));
        out.push_str("; }");
        out.into_bytes()
    };
    let mut inputs: Vec<Vec<u8>> = vec![
        b"\xff\xfe#stars { opacity: 1 }".to_vec(),
        b"#stars { opacity: 1 }\0#hud { }".to_vec(),
        deep("calc(1 + ", ")", 10_000),
        deep("var(--a, ", ")", 10_000),
        deep("(", ")", 50_000),
        "{".repeat(100_000).into_bytes(),
        "@media (min-width: 1px) { ".repeat(5_000).into_bytes(),
    ];
    let mut at_cap = b"#stars { opacity: 1 }\n".repeat(frontends::MAX_INPUT_BYTES / 22);
    at_cap.resize(frontends::MAX_INPUT_BYTES, b' ');
    inputs.push(at_cap);
    for input in &inputs {
        mutate::guarded("author_css edge", input, &frontends::check_css);
    }

    let ts: Vec<Vec<u8>> = vec![
        b"\xc3\x28 export default 1;".to_vec(),
        b"const a = 1;\0".to_vec(),
        format!("const a = {}1{};", "(".repeat(20_000), ")".repeat(20_000)).into_bytes(),
        format!("const a = {}1{};", "[".repeat(20_000), "]".repeat(20_000)).into_bytes(),
        format!("const a = {};", "-".repeat(50_000)).into_bytes(),
        format!("function f() {{ {} }}", "if (1) { ".repeat(10_000)).into_bytes(),
        "`${".repeat(10_000).into_bytes(),
        "x".repeat(frontends::MAX_INPUT_BYTES).into_bytes(),
    ];
    for input in &ts {
        mutate::guarded("author_ts edge", input, &frontends::check_ts);
        mutate::guarded("author_pipeline edge", input, &frontends::check_pipeline);
    }
}

// ---------------------------------------------------------------------------------------------
// Regressions: minimised reproducers of failures the sweeps found, kept verbatim (also under
// `fuzz/corpus/<target>/regress-*` so libFuzzer starts from them).

/// Found by `author_ts`: a numeric literal that overflows to an infinity (`1e309`) in built-in
/// parameters produced neither a module nor a diagnostic (`serde_json::Number::from_f64`
/// returned `None` and lowering stopped silently).
const REGRESS_TS_INFINITE_BUILTIN_NUMBER: &[u8] = b"import{defineScene,param,builtin,overlay}from\"@asciiwall/sdk\"\nconst params={accent:param.color({default:\"#f547ff\",label:\"e\"})}\nexport default defineScene({id:\"c\",params,presets:{r:{accent:\"#b547ff\"},e:{accent:\"#98ffff\"}},layers:[builtin(\"b\",\"d\",{e:5,d:1e309}),overlay(\"a\",(o)=>o.box({class:[\"r\"]},[o.box({class:[\"d\"]},[o.clock({id:\"e\",format:\"HH:mm\"}),o.box({class:[\"m\"]},[o.clock({id:\"d\",format:\"yyyy-MM-dd\"}),o.text(\"l\",{class:[\"r\"]})])])]))]})";

/// Found by `author_pipeline`: a `builtin` layer whose kind and parameters the engine's node
/// schema rejects compiled to a `scene.json` that import then refused.
const REGRESS_PIPELINE_BUILTIN_SCHEMA: &[u8] = b"import{defineScene,field,overlay,builtin,group,math,type Cell,type Time,type Params,type CellOut}from\"@asciiwall/sdk\";const params={};const glow=(c:Cell,e,p:Params<s>):CellOut=>{return{intensity:math.clamp(math.length(c.pos),0,1)}};export default defineScene({id:\"h\",params,layers:[group(\"p\",[builtin(\"s\",\"o\",{e:4,r:\"\"}),field(\"g\",glow,{class:[\"s\"]})]),overlay(\"h\",(o)=>o.box({class:[\"c\"]},[o.clock({format:\"HH:mm\"}),o.text(\"a\")]))]})\x00.n{display:flex;justify-content:space-between}";

/// #673: a particle update returning a conditional used to fail during IR lowering.
const REGRESS_PIPELINE_PARTICLE_CONDITIONAL_RETURN: &[u8] =
    br#"import { defineScene, particles, vec2, type StepCtx } from "@asciiwall/sdk";
interface M { x: number; y: number }
function update(m: M, ctx: StepCtx): M | null {
  return m.y > 1 ? null : { x: m.x, y: m.y + ctx.dt };
}
export default defineScene({
  id: "particles",
  layers: [particles<M>("m", {
    capacity: 1,
    spawn: () => ({ x: 0, y: 0 }),
    update,
    draw: (m) => ({ pos: vec2(m.x, m.y), intensity: 1 }),
  })],
});
"#;

fn ts_codes(source: &[u8]) -> Vec<(ascii_author::Code, String)> {
    ascii_author::check_module(source)
        .diagnostics
        .into_iter()
        .map(|d| (d.code, d.message))
        .collect()
}

#[test]
fn regress_ts_infinite_builtin_number() {
    mutate::guarded(
        "regress",
        REGRESS_TS_INFINITE_BUILTIN_NUMBER,
        &frontends::check_ts,
    );
    let codes = ts_codes(REGRESS_TS_INFINITE_BUILTIN_NUMBER);
    assert!(
        codes
            .iter()
            .any(|(code, message)| *code == ascii_author::Code::Ty007 && message.contains("finite")),
        "{codes:?}"
    );
    // The negated form takes the same path.
    let negated = br#"import { defineScene, builtin } from "@asciiwall/sdk";
export default defineScene({ id: "c", layers: [builtin("b", "starfield", { count: -1e400 })] });"#;
    mutate::guarded("regress", negated, &frontends::check_ts);
    let codes = ts_codes(negated);
    assert!(
        codes
            .iter()
            .any(|(code, message)| *code == ascii_author::Code::Ty007 && message.contains("finite")),
        "{codes:?}"
    );
    // Holes and spreads in a parameter array are rejected with a diagnostic, never silently.
    for source in [
        r#"import { defineScene, builtin } from "@asciiwall/sdk";
export default defineScene({ id: "c", layers: [builtin("b", "starfield", { list: [1, , 2] })] });"#,
        r#"import { defineScene, builtin } from "@asciiwall/sdk";
const xs = [1, 2];
export default defineScene({ id: "c", layers: [builtin("b", "starfield", { list: [...xs] })] });"#,
    ] {
        mutate::guarded("regress", source.as_bytes(), &frontends::check_ts);
        assert!(ascii_author::check_module(source.as_bytes()).has_errors());
    }
}

#[test]
fn regress_pipeline_builtin_schema() {
    mutate::guarded(
        "regress",
        REGRESS_PIPELINE_BUILTIN_SCHEMA,
        &frontends::check_pipeline,
    );
    let (script, stylesheet) = mutate::split_pipeline(REGRESS_PIPELINE_BUILTIN_SCHEMA);
    let output = frontends::build_engine(&ascii_author::BuildInput {
        script,
        script_name: "src/scene.ts",
        stylesheet,
        stylesheet_name: "src/style.css",
    });
    assert!(output.build.is_none());
    let found = output
        .diagnostics
        .iter()
        .find(|d| d.diagnostic.code == ascii_author::Code::Cg004)
        .expect("SDK-CG004");
    let span = found.diagnostic.primary.span;
    let text = std::str::from_utf8(&script[span.start as usize..span.end as usize]).unwrap();
    assert_eq!(text, r#"builtin("s","o",{e:4,r:""})"#);
}

#[test]
fn regress_pipeline_particle_conditional_return() {
    let script = REGRESS_PIPELINE_PARTICLE_CONDITIONAL_RETURN;
    mutate::guarded("regress", script, &frontends::check_pipeline);
    let input = ascii_author::BuildInput {
        script,
        script_name: "src/scene.ts",
        stylesheet: None,
        stylesheet_name: "src/style.css",
    };
    let output = frontends::build_engine(&input);
    assert!(
        output.build.is_some(),
        "{}",
        output.render_diagnostics(&input)
    );
}

#[test]
fn regression_samples_are_in_the_corpus() {
    for (target, sample) in [
        ("author_ts", REGRESS_TS_INFINITE_BUILTIN_NUMBER),
        ("author_pipeline", REGRESS_PIPELINE_BUILTIN_SCHEMA),
        (
            "author_pipeline",
            REGRESS_PIPELINE_PARTICLE_CONDITIONAL_RETURN,
        ),
    ] {
        assert!(
            corpus::load_named(MANIFEST, target)
                .iter()
                .any(|(name, bytes)| name.starts_with("regress-") && bytes == sample),
            "{target}: the regression sample is missing from fuzz/corpus/{target}"
        );
    }
}
