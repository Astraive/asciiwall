//! SDK-007: code generation from the TypeScript HIR and compiled CSS to verified, canonical
//! scene 1.4 documents.
//!
//! The corpus under `tests/fixtures/codegen/` is compiled and every document is checked with
//! the package validator and the engine verifier; recompiling must give identical bytes and the
//! budget report must equal the verifier's numbers. Three small scenes are pinned as golden
//! `scene.json` snapshots (regenerate with `ASCIIWALL_REGENERATE_GOLDEN=1` and review the diff).

use std::fmt::Write as _;
use std::path::PathBuf;

use ascii_author::codegen::{BuildOutput, input_sha256};
use ascii_author::diagnostics::{Code, Severity};
use ascii_author::{BuildInput, SourceKind, build};
use ascii_program::ir::SceneProgram;
use ascii_program::limits::{MAX_REGISTERS, MAX_STATIC_COST};
use ascii_program::opcodes::Opcode;
use ascii_program::{
    NodeBinding, NodeRef, Uniforms, VerifiedLayer, VerifiedProgram, Vm, decode_sections,
    verify_scene,
};
use serde_json::Value;

const CORPUS: &[&str] = &["pulse", "sparks", "hud", "starfield", "aurora", "rings"];
const GOLDEN: &[&str] = &["pulse", "sparks", "hud"];

fn fixture_dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/codegen")
        .join(name)
}

struct Sources {
    script: Vec<u8>,
    stylesheet: Option<Vec<u8>>,
}

impl Sources {
    fn fixture(name: &str) -> Self {
        let dir = fixture_dir(name);
        Self {
            script: std::fs::read(dir.join("scene.ts")).unwrap(),
            stylesheet: std::fs::read(dir.join("style.css")).ok(),
        }
    }

    fn inline(script: &str, stylesheet: Option<&str>) -> Self {
        Self {
            script: script.as_bytes().to_vec(),
            stylesheet: stylesheet.map(|css| css.as_bytes().to_vec()),
        }
    }

    fn input(&self) -> BuildInput<'_> {
        BuildInput {
            script: &self.script,
            script_name: "src/scene.ts",
            stylesheet: self.stylesheet.as_deref(),
            stylesheet_name: "src/style.css",
        }
    }

    fn build(&self) -> BuildOutput {
        build(&self.input())
    }

    /// Builds and requires success, printing the diagnostics otherwise.
    fn accept(&self) -> ascii_author::Build {
        let output = self.build();
        assert!(
            !output.has_errors(),
            "{}",
            output.render_diagnostics(&self.input())
        );
        output.build.expect("a build without errors has output")
    }

    /// Builds and requires failure with `code`, returning that diagnostic's rendering.
    fn reject(&self, code: Code) -> (ascii_author::BuildDiagnostic, String) {
        let output = self.build();
        let rendered = output.render_diagnostics(&self.input());
        assert!(output.build.is_none(), "expected {code} but it built");
        let found = output
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.diagnostic.code == code)
            .unwrap_or_else(|| panic!("expected {code}, got:\n{rendered}"))
            .clone();
        (found, rendered)
    }
}

/// Field-layer scene around `body` (the statements of `(c, t, p) => { ... }`).
fn field_scene(params: &str, helpers: &str, body: &str) -> String {
    format!(
        r#"import {{ defineScene, param, field, math, noise, color, glyph, vec2, num, css, type Cell, type Time, type Params, type CellOut }} from "@asciiwall/sdk";

const params = {{ {params} }};

{helpers}

const f = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {{
{body}
}};

export default defineScene({{ id: "probe", params, layers: [field("probe", f)] }});
"#
    )
}

/// The decoded scene sections and node references of a document, as the engine sees them.
fn decode(document: &Value) -> (SceneProgram, Vec<(String, Value)>) {
    let program = decode_sections(document)
        .expect("sections decode")
        .expect("scene 1.4 sections present");
    let nodes = document["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| {
            (
                node["id"].as_str().unwrap().to_owned(),
                node["params"].clone(),
            )
        })
        .collect();
    (program, nodes)
}

/// Verifies a document with the engine's own verifier and returns `(program id, cost)` pairs.
fn verifier_costs(text: &str, pointer: bool) -> Vec<(String, u32)> {
    let document: Value = serde_json::from_str(text).unwrap();
    let (program, nodes) = decode(&document);
    let kinds: Vec<String> = document["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["kind"].as_str().unwrap().to_owned())
        .collect();
    let fields: Vec<_> = nodes
        .iter()
        .zip(&kinds)
        .map(|((_, params), kind)| match kind.as_str() {
            "program-field" => Some(ascii_program::decode_program_field_at(params, None).unwrap()),
            _ => None,
        })
        .collect();
    let particles: Vec<_> = nodes
        .iter()
        .zip(&kinds)
        .map(|((_, params), kind)| match kind.as_str() {
            "particle-system" => {
                Some(ascii_program::decode_particle_system_at(params, None).unwrap())
            }
            _ => None,
        })
        .collect();
    let overlays: Vec<_> = nodes
        .iter()
        .zip(&kinds)
        .map(|((_, params), kind)| match kind.as_str() {
            "overlay-layout" => {
                Some(ascii_program::decode_overlay_layout_at(params, None).unwrap())
            }
            _ => None,
        })
        .collect();
    let refs: Vec<NodeRef<'_>> = nodes
        .iter()
        .enumerate()
        .map(|(index, (id, _))| NodeRef {
            id,
            binding: if let Some(field) = &fields[index] {
                NodeBinding::ProgramField(field)
            } else if let Some(system) = &particles[index] {
                NodeBinding::ParticleSystem(system)
            } else if let Some(overlay) = &overlays[index] {
                NodeBinding::OverlayLayout(overlay)
            } else {
                NodeBinding::Builtin
            },
        })
        .collect();
    let verified = verify_scene(&program, &refs, pointer).expect("the engine verifier accepts");
    let mut costs = Vec::new();
    for layer in verified.layers() {
        match layer {
            VerifiedLayer::Field { program, .. } => {
                costs.push((program.id().as_str().to_owned(), program.static_cost()));
            }
            VerifiedLayer::Particles {
                spawn,
                update,
                draw,
                ..
            } => {
                for program in [spawn, update, draw] {
                    costs.push((program.id().as_str().to_owned(), program.static_cost()));
                }
            }
        }
    }
    costs
}

#[test]
fn corpus_validates_verifies_and_rebuilds_identically() {
    for name in CORPUS {
        let sources = Sources::fixture(name);
        let first = sources.accept();
        // The package validator (scene 1.4 schema, graph rules, bindings, verifier, preflight).
        ascii_package::validate_scene_document(first.scene_json.as_bytes())
            .unwrap_or_else(|error| panic!("{name}: package validation failed: {error:?}"));
        // The engine verifier directly, with the capability the build reports.
        let pointer = first.capabilities.contains(&"pointer");
        let costs = verifier_costs(&first.scene_json, pointer);
        assert!(!costs.is_empty(), "{name} has programs");
        // Byte-identical rebuild, scene and source map alike.
        let second = sources.accept();
        assert_eq!(first.scene_json, second.scene_json, "{name}: scene differs");
        assert_eq!(
            first.source_map_json, second.source_map_json,
            "{name}: source map differs"
        );
        // Canonical text: LF only, one trailing newline, ASCII-sorted keys at every level.
        for text in [&first.scene_json, &first.source_map_json] {
            assert!(!text.contains('\r'), "{name}: CR in output");
            assert!(text.ends_with("}\n") && !text.ends_with("\n\n"));
            let value: Value = serde_json::from_str(text).unwrap();
            assert_eq!(&ascii_author::codegen::emit::canonical(&value), text);
        }
    }
}

#[test]
fn budget_report_equals_the_verifier_for_every_corpus_program() {
    for name in CORPUS {
        let build = Sources::fixture(name).accept();
        let pointer = build.capabilities.contains(&"pointer");
        let mut verifier = verifier_costs(&build.scene_json, pointer);
        let mut report: Vec<(String, u32)> = build
            .report
            .programs
            .iter()
            .map(|program| (program.id.as_str().to_owned(), program.static_cost))
            .collect();
        verifier.sort();
        report.sort();
        assert_eq!(report, verifier, "{name}");
        for program in &build.report.programs {
            assert_eq!(program.limit, MAX_STATIC_COST);
            assert!(program.static_cost <= program.limit);
            assert!(program.registers <= MAX_REGISTERS);
        }
        // The import budget is what the package validator checks; the reference grid figure
        // is informational and present for every corpus scene.
        assert!(build.report.reference.is_ok(), "{name}");
        assert_eq!(build.report.reference_cells, 240 * 68);
    }
}

#[test]
fn golden_scene_snapshots_match() {
    let regenerate = std::env::var_os("ASCIIWALL_REGENERATE_GOLDEN").is_some();
    for name in GOLDEN {
        let build = Sources::fixture(name).accept();
        let path = fixture_dir(name).join("scene.json");
        if regenerate {
            std::fs::write(&path, &build.scene_json).unwrap();
            continue;
        }
        let golden = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("missing golden {}", path.display()));
        assert_eq!(
            build.scene_json, golden,
            "{name}: scene.json differs from the golden snapshot; if the change is intended, \
             rerun with ASCIIWALL_REGENERATE_GOLDEN=1 and review the diff"
        );
    }
}

#[test]
fn authoring_block_records_provenance_only() {
    let sources = Sources::fixture("pulse");
    let build = sources.accept();
    let document: Value = serde_json::from_str(&build.scene_json).unwrap();
    let authoring = &document["authoring"];
    assert_eq!(authoring["compiler"], "ascii-author");
    assert_eq!(authoring["compiler_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(authoring["ir_version"], 1);
    let hash = input_sha256(&sources.input());
    let hex: String = hash.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    });
    assert_eq!(authoring["input_sha256"], hex.as_str());
    // A change to either source changes the hash; moving bytes between them does too.
    let mut edited = Sources::fixture("pulse");
    edited.stylesheet.as_mut().unwrap().push(b'\n');
    assert_ne!(input_sha256(&edited.input()), hash);
    let joined = Sources::inline("ab", Some("c"));
    let shifted = Sources::inline("a", Some("bc"));
    assert_ne!(
        input_sha256(&joined.input()),
        input_sha256(&shifted.input())
    );
    let none = Sources::inline("a", None);
    let empty = Sources::inline("a", Some(""));
    assert_ne!(input_sha256(&none.input()), input_sha256(&empty.input()));
    // No absolute paths, timestamps or source text leak into the document.
    for forbidden in ["src/scene.ts", "style.css", ":\\", "defineScene", "math."] {
        assert!(!build.scene_json.contains(forbidden), "{forbidden}");
    }
}

#[test]
fn source_map_is_a_separate_file_covering_every_op() {
    let sources = Sources::fixture("starfield");
    let build = sources.accept();
    assert!(!build.scene_json.contains("scene.map"));
    let map: Value = serde_json::from_str(&build.source_map_json).unwrap();
    assert_eq!(map["format"], "asciiwall-scene-map");
    assert_eq!(map["scene"], "scene.json");
    assert_eq!(map["sources"][0], "src/scene.ts");
    let document: Value = serde_json::from_str(&build.scene_json).unwrap();
    let programs = document["programs"].as_array().unwrap();
    let mapped = map["programs"].as_array().unwrap();
    assert_eq!(programs.len(), mapped.len());
    let script = String::from_utf8(sources.script.clone()).unwrap();
    for (program, entry) in programs.iter().zip(mapped) {
        assert_eq!(program["id"], entry["id"]);
        let ops = program["ops"].as_array().unwrap();
        let spans = entry["ops"].as_array().unwrap();
        assert_eq!(ops.len(), spans.len(), "{}", program["id"]);
        for span in spans {
            let [line, column, start, end] = [0, 1, 2, 3].map(|i| span[i].as_u64().unwrap());
            assert!(line >= 1 && column >= 1 && start <= end);
            assert!(end as usize <= script.len());
        }
    }
    // The update program's recycle points at the `return null` statement.
    let update = programs
        .iter()
        .position(|program| program["id"] == "stars-update")
        .unwrap();
    let recycle = programs[update]["ops"]
        .as_array()
        .unwrap()
        .iter()
        .position(|op| op[0] == "recycle")
        .unwrap();
    let span = &mapped[update]["ops"][recycle];
    let (start, end) = (
        span[2].as_u64().unwrap() as usize,
        span[3].as_u64().unwrap() as usize,
    );
    assert!(
        script[start..end].contains("return null"),
        "{:?}",
        &script[start..end]
    );
}

#[test]
fn scene_graph_composites_layers_bottom_to_top() {
    let build = Sources::fixture("aurora").accept();
    let document: Value = serde_json::from_str(&build.scene_json).unwrap();
    let ids: Vec<&str> = document["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect();
    // sky, the `main` group (haze under aurora), the hud overlay, joined by composites.
    assert_eq!(
        ids,
        [
            "sky",
            "haze",
            "aurora",
            "main",
            "hud",
            "composite-1",
            "composite-2"
        ]
    );
    assert_eq!(document["output"], "composite-2");
    let edges: Vec<(&str, &str, u64)> = document["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| {
            (
                edge["from"].as_str().unwrap(),
                edge["to"].as_str().unwrap(),
                edge["slot"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        edges,
        [
            ("haze", "main", 0),
            ("aurora", "main", 1),
            ("sky", "composite-1", 0),
            ("main", "composite-1", 1),
            ("composite-1", "composite-2", 0),
            ("hud", "composite-2", 1),
        ]
    );
    // Overlay widgets get stable generated ids; the builtin keeps its registry kind and params.
    let hud = &document["nodes"][4];
    assert_eq!(hud["kind"], "overlay-layout");
    let widgets: Vec<&str> = hud["params"]["widgets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|widget| widget["id"].as_str().unwrap())
        .collect();
    assert_eq!(widgets, ["box-0", "clock-1", "text-2"]);
    assert_eq!(document["nodes"][0]["kind"], "noise-field");
    assert_eq!(document["nodes"][0]["params"]["scale"], 0.4);
    // Presets go to the package manifest, not the scene.
    assert!(document.get("presets").is_none());
}

#[test]
fn particle_layers_become_one_system_with_three_programs() {
    let build = Sources::fixture("starfield").accept();
    let document: Value = serde_json::from_str(&build.scene_json).unwrap();
    let node = &document["nodes"][0];
    assert_eq!(node["kind"], "particle-system");
    assert_eq!(node["params"]["spawn"], "stars-spawn");
    assert_eq!(node["params"]["update"], "stars-update");
    assert_eq!(node["params"]["draw"], "stars-draw");
    assert_eq!(node["params"]["active_param"], "count");
    assert_eq!(node["params"]["state"], serde_json::json!(["x", "y", "z"]));
    assert_eq!(build.capabilities, ["pointer"]);
    assert_eq!(build.presets.len(), 3);
    assert_eq!(build.features, [ascii_program::SCENE_PROGRAM_FEATURE]);
}

const PARTICLE_CONDITIONAL_SCENE: &str =
    include_str!("../../../fuzz/corpus/author_pipeline/regress-particle-conditional-return");
const PARTICLE_CONDITIONAL_EXPR: &str = "m.y > 1 ? null : { x: m.x, y: m.y + ctx.dt }";

fn particle_update_source(body: &str) -> String {
    PARTICLE_CONDITIONAL_SCENE.replace(&format!("return {PARTICLE_CONDITIONAL_EXPR};"), body)
}

fn verified_particle_update(source: &str) -> VerifiedProgram {
    let build = Sources::inline(source, None).accept();
    let document: Value = serde_json::from_str(&build.scene_json).unwrap();
    let (program, nodes) = decode(&document);
    let [(id, params)] = nodes.as_slice() else {
        panic!("expected one particle system");
    };
    let system = ascii_program::decode_particle_system_at(params, None).unwrap();
    let verified = verify_scene(
        &program,
        &[NodeRef {
            id,
            binding: NodeBinding::ParticleSystem(&system),
        }],
        false,
    )
    .unwrap();
    let Some(VerifiedLayer::Particles { update, .. }) = verified.into_layers().pop() else {
        panic!("expected a verified particle system");
    };
    update
}

#[test]
fn particle_conditional_return_matches_imperative() {
    use ascii_program::fixed::ONE;

    let simple = format!("return {PARTICLE_CONDITIONAL_EXPR};");
    let cases = [
        (
            simple.as_str(),
            "if (m.y > 1) return null; return { x: m.x, y: m.y + ctx.dt };",
        ),
        (
            r#"for (let i = 0; i < 2; i++) {
    if (m.x < 0) return m.y <= 1 ? { y: m.y + ctx.dt, x: m.x }
                                : m.y <= 2 ? { y: m.y - ctx.dt, x: m.x * 2 } : null;
  }
  return { x: m.x + 4, y: m.y };"#,
            r#"for (let i = 0; i < 2; i++) {
    if (m.x < 0) {
      if (m.y <= 1) return { x: m.x, y: m.y + ctx.dt };
      if (m.y <= 2) return { x: m.x * 2, y: m.y - ctx.dt };
      return null;
    }
  }
  return { x: m.x + 4, y: m.y };"#,
        ),
        ("return m.y > 1 ? null : null;", "return null;"),
        (
            "return false ? null : { x: m.x, y: m.y + ctx.dt };",
            "return { x: m.x, y: m.y + ctx.dt };",
        ),
    ];
    let mut vm = Vm::new();
    let uniforms = Uniforms::new(7, 60);
    for (conditional, imperative) in cases {
        let candidate = verified_particle_update(&particle_update_source(conditional));
        let reference = verified_particle_update(&particle_update_source(imperative));
        for x in [-ONE, ONE] {
            for y in [0, ONE, 2 * ONE, 3 * ONE] {
                let mut run = |program: &VerifiedProgram| {
                    let mut state = [x, y];
                    let mut rng = 5;
                    let result = vm
                        .run_update(program, &uniforms, 0, &mut rng, &mut state)
                        .unwrap();
                    (result.recycle, state)
                };
                assert_eq!(run(&candidate), run(&reference), "{conditional}, {x}, {y}");
            }
        }
    }
}

#[test]
fn particle_conditional_return_preserves_branch_spans() {
    let source = PARTICLE_CONDITIONAL_SCENE;
    let build = Sources::inline(source, None).accept();
    let document: Value = serde_json::from_str(&build.scene_json).unwrap();
    let map: Value = serde_json::from_str(&build.source_map_json).unwrap();
    let index = document["programs"]
        .as_array()
        .unwrap()
        .iter()
        .position(|program| program["id"] == "m-update")
        .unwrap();
    let ops = document["programs"][index]["ops"].as_array().unwrap();
    let spans = map["programs"][index]["ops"].as_array().unwrap();
    let find = |opcode: &str, text: &str| {
        ops.iter()
            .zip(spans)
            .position(|(op, span)| {
                let start = span[2].as_u64().unwrap() as usize;
                let end = span[3].as_u64().unwrap() as usize;
                op[0] == opcode && &source[start..end] == text
            })
            .unwrap_or_else(|| panic!("missing `{opcode}` at `{text}`"))
    };
    let branch = find("if", PARTICLE_CONDITIONAL_EXPR);
    let alternative = find("else", PARTICLE_CONDITIONAL_EXPR);
    let advance = find("add.fx", "m.y + ctx.dt");
    let end = find("end", PARTICLE_CONDITIONAL_EXPR);
    assert!(branch < alternative && alternative < advance && advance < end);
}

#[test]
fn particle_conditional_return_rejects_nullable_helper_result() {
    let source = particle_update_source("return next(m);").replace(
        "function update(",
        "function next(m: M) { return m.y > 1 ? null : m; }\nfunction update(",
    );
    let (found, _) = Sources::inline(&source, None).reject(Code::Ty003);
    let span = found.diagnostic.primary.span;
    assert_eq!(&source[span.start as usize..span.end as usize], "next(m)");
    assert!(found.diagnostic.message.contains("nullable"));
}

/// Requirement 3: a TS read of a CSS variable is a uniform load, never per-cell CSS work, and
/// no program can write one.
#[test]
fn css_reads_are_uniform_loads_and_programs_never_write_css() {
    for name in CORPUS {
        let build = Sources::fixture(name).accept();
        let document: Value = serde_json::from_str(&build.scene_json).unwrap();
        let (program, _) = decode(&document);
        for compiled in program.programs() {
            for op in &compiled.ops {
                assert!(
                    !matches!(op.opcode, Opcode::StOut | Opcode::StState)
                        || !op
                            .operands
                            .iter()
                            .any(|operand| matches!(operand, ascii_program::ir::Operand::Var(_))),
                    "{name}: a program writes a CSS variable"
                );
            }
        }
    }
    let build = Sources::fixture("pulse").accept();
    assert!(build.scene_json.contains(r#"["ld.var", "#));
}

#[test]
fn linking_undeclared_css_variable_fails() {
    let sources = Sources::inline(
        &field_scene(
            "",
            "",
            r#"  return { intensity: css.number("--missing") };"#,
        ),
        Some(":root { --present: 1; }"),
    );
    let (found, rendered) = sources.reject(Code::Lk001);
    assert_eq!(found.source, SourceKind::Script);
    assert!(rendered.contains("--missing"), "{rendered}");
    let span = found.diagnostic.primary.span;
    let script = String::from_utf8(sources.script.clone()).unwrap();
    assert!(script[span.start as usize..span.end as usize].contains("--missing"));
    // No stylesheet at all: the same diagnostic.
    Sources::inline(
        &field_scene(
            "",
            "",
            r#"  return { intensity: css.number("--missing") };"#,
        ),
        None,
    )
    .reject(Code::Lk001);
}

#[test]
fn linking_type_mismatch_fails() {
    // `css.color` on a registered length.
    let sources = Sources::inline(
        &field_scene(
            "",
            "",
            r#"  return { intensity: 1, fg: css.color("--gap") };"#,
        ),
        Some(
            r#"@property --gap { syntax: "<length>"; inherits: true; initial-value: 4px; }
:root { --gap: 8px; }"#,
        ),
    );
    let (_, rendered) = sources.reject(Code::Lk002);
    assert!(rendered.contains("--gap"), "{rendered}");
    // `css.number` on an inferred colour.
    Sources::inline(
        &field_scene("", "", r#"  return { intensity: css.number("--ink") };"#),
        Some(":root { --ink: #ff0000ff; }"),
    )
    .reject(Code::Lk002);
}

#[test]
fn linking_unknown_param_reference_fails() {
    // From TypeScript.
    let (_, rendered) = Sources::inline(
        &field_scene(
            r#"speed: param.number({ default: 1, min: 0, max: 2 })"#,
            "",
            r#"  return { intensity: css.number("--param-nope") };"#,
        ),
        None,
    )
    .reject(Code::Lk003);
    assert!(rendered.contains("--param-nope"), "{rendered}");
    // From CSS: the stylesheet diagnostic points into the stylesheet.
    let (found, _) = Sources::inline(
        &field_scene(
            r#"speed: param.number({ default: 1, min: 0, max: 2 })"#,
            "",
            r#"  return { intensity: css.number("--k") };"#,
        ),
        Some(":root { --k: var(--param-nope); }"),
    )
    .reject(Code::Css013);
    assert_eq!(found.source, SourceKind::Stylesheet);
    // A declared param read through CSS links and compiles to `ld.param`-free CSS evaluation.
    let build = Sources::inline(
        &field_scene(
            r#"speed: param.number({ default: 1, min: 0, max: 2 })"#,
            "",
            r#"  return { intensity: css.number("--k") * css.number("--param-speed") };"#,
        ),
        Some(":root { --k: calc(var(--param-speed) * 0.5); }"),
    )
    .accept();
    assert!(build.scene_json.contains(r#"["ld.param", "#));
    assert!(build.scene_json.contains(r#"["ld.var", "#));
}

#[test]
fn css_variable_declared_only_inside_a_media_query_links_to_its_initial_value() {
    let build = Sources::inline(
        &field_scene("", "", r#"  return { intensity: css.number("--dim") };"#),
        Some("@media (prefers-reduced-motion: reduce) { :root { --dim: 0.5; } }"),
    )
    .accept();
    let document: Value = serde_json::from_str(&build.scene_json).unwrap();
    let properties = document["style"]["properties"].as_array().unwrap();
    assert_eq!(properties.len(), 1);
    assert_eq!(properties[0]["name"], "--dim");
    assert_eq!(document["style"]["rules"][0]["when"], 0);
    ascii_package::validate_scene_document(build.scene_json.as_bytes()).unwrap();
}

#[test]
fn unused_params_are_kept_for_the_settings_surface() {
    let build = Sources::fixture("rings").accept();
    let document: Value = serde_json::from_str(&build.scene_json).unwrap();
    let ids: Vec<&str> = document["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| param["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["rings", "mode", "invert", "scale", "unused"]);
    assert!(!build.scene_json.contains(r#""unused"]"#));
}

#[test]
fn param_loop_bound_compiles_to_a_static_trip_with_an_early_break() {
    let build = Sources::fixture("rings").accept();
    let document: Value = serde_json::from_str(&build.scene_json).unwrap();
    let ops = document["programs"][0]["ops"].as_array().unwrap();
    let at = ops.iter().position(|op| op[0] == "loop").unwrap();
    // The trip count is the parameter's declared maximum (4); the live bound breaks early.
    assert_eq!(ops[at][1], 4);
    assert_eq!(ops[at + 1][0], "ge.i32");
    assert_eq!(ops[at + 2][0], "break_if");
    // The bound is loaded once, before the loop.
    let load = ops
        .iter()
        .position(|op| op[0] == "ld.param" && op[2] == "rings")
        .unwrap();
    assert!(load < at);
}

#[test]
fn register_pressure_up_to_the_limit_compiles_and_over_it_fails() {
    let program = |count: usize| {
        let mut body = String::new();
        for index in 0..count {
            let _ = writeln!(
                body,
                "  const a{index} = c.pos.x * {}.{index:04};",
                1 + index % 3
            );
        }
        body.push_str("  let s = 0;\n");
        for index in 0..count {
            let _ = writeln!(body, "  s = s + a{index};");
        }
        body.push_str("  return { intensity: s };");
        field_scene("", "", &body)
    };
    let build = Sources::inline(&program(240), None).accept();
    let registers = build.report.programs[0].registers;
    assert!(
        registers > 240 && registers <= MAX_REGISTERS,
        "{registers} registers"
    );
    let (found, rendered) = Sources::inline(&program(300), None).reject(Code::Cg001);
    assert!(rendered.contains("256"), "{rendered}");
    assert_eq!(found.diagnostic.severity, Severity::Error);
}

#[test]
fn helper_inlining_over_the_op_limit_fails() {
    let helper = "function h(v: number): number {\n  return math.sin(v) * 0.5 + math.cos(v * 2) * 0.25 + math.abs(v - 0.5) * 0.125;\n}";
    let calls = |count: usize| {
        let mut body = String::from("  let v = c.pos.x;\n");
        for _ in 0..count {
            body.push_str("  v = h(v);\n");
        }
        body.push_str("  return { intensity: v };");
        field_scene("", helper, &body)
    };
    // A handful of calls inline fine.
    let build = Sources::inline(&calls(8), None).accept();
    assert!(!build.scene_json.contains("\"h\""));
    let (found, rendered) = Sources::inline(&calls(400), None).reject(Code::Cg002);
    assert!(rendered.contains("4096"), "{rendered}");
    assert!(found.diagnostic.help.is_some());
}

#[test]
fn over_budget_program_fails_with_the_verifier_numbers_at_the_hot_span() {
    let body = "  let s = 0;\n  for (let i = 0; i < 256; i++) {\n    s = s + noise.fbm2(c.pos * num(i), 6);\n  }\n  return { intensity: s };";
    let sources = Sources::inline(&field_scene("", "", body), None);
    let (found, rendered) = sources.reject(Code::Bg001);
    let script = String::from_utf8(sources.script.clone()).unwrap();
    let span = found.diagnostic.primary.span;
    assert!(
        script[span.start as usize..span.end as usize].contains("noise.fbm2"),
        "{rendered}"
    );
    assert!(rendered.contains("runs 256 times"), "{rendered}");
    assert!(rendered.contains("8192"), "{rendered}");
    // The cost in the message is the verifier's for the same program: shrinking the trip
    // count until it fits gives a document whose verified cost matches the report.
    let fits = "  let s = 0;\n  for (let i = 0; i < 4; i++) {\n    s = s + noise.fbm2(c.pos * num(i), 6);\n  }\n  return { intensity: s };";
    let build = Sources::inline(&field_scene("", "", fits), None).accept();
    let costs = verifier_costs(&build.scene_json, false);
    assert_eq!(costs[0].1, build.report.programs[0].static_cost);
    let per_iteration = build.report.programs[0].static_cost / 4;
    let reported: u64 = rendered
        .split("costs ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|number| number.parse().ok())
        .unwrap();
    assert!(reported > u64::from(MAX_STATIC_COST));
    assert!(reported >= u64::from(per_iteration) * 250);
}

#[test]
fn structural_errors_are_coded() {
    let lone_group = r#"import { defineScene, field, group, type Cell, type Time, type Params, type CellOut } from "@asciiwall/sdk";
const params = {};
const f = (c: Cell, t: Time, p: Params<typeof params>): CellOut => ({ intensity: 1 });
export default defineScene({ id: "g", params, layers: [group("only", [field("a", f)])] });
"#;
    let (_, rendered) = Sources::inline(lone_group, None).reject(Code::Cg003);
    assert!(rendered.contains("group `only`"), "{rendered}");
}

#[test]
fn constant_folding_uses_engine_arithmetic() {
    // `math.TAU * 0.5` and `math.sin(0)` fold at compile time; only the folded constants remain.
    let build = Sources::inline(
        &field_scene(
            "",
            "",
            "  const k = math.TAU * 0.5 + math.sin(0);\n  return { intensity: c.pos.x * k };",
        ),
        None,
    )
    .accept();
    let document: Value = serde_json::from_str(&build.scene_json).unwrap();
    let ops = document["programs"][0]["ops"].as_array().unwrap();
    assert!(!ops.iter().any(|op| op[0] == "call"));
    let consts = document["programs"][0]["consts"].as_array().unwrap();
    let tau = (std::f64::consts::TAU * 65_536.0).round() as i32;
    let expected = ascii_program::vm::fold_op(Opcode::MulFx, &[[tau, 0, 0], [32768, 0, 0]])
        .expect("mul.fx folds")[0];
    assert!(
        consts
            .iter()
            .any(|value| value.as_i64() == Some(i64::from(expected)))
    );
}
