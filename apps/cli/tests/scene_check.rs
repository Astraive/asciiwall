//! `asciiwall scene check` runs the SDK-006 TypeScript front end (`ascii-author`) end to end.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const STARFIELD: &str = r##"import { defineScene, param, particles, css, math, vec2, type Rng, type StepCtx, type DrawCtx } from "@asciiwall/sdk";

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
  },
  layers: [
    particles<Star>("stars", { capacity: 20000, active: (p) => p.count, emit: { perStepMax: 256 }, spawn, update, draw }),
  ],
});
"##;

/// A field scene with an unbounded loop that also reads the forbidden `Math` global: two coded
/// subset errors on known lines.
const REJECTED: &str = "import { defineScene, param, field, type Cell, type Time, type CellOut, type Params } from \"@asciiwall/sdk\";\n\
const params = { speed: param.number({ default: 1, min: 0, max: 4 }) };\n\
const fx = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {\n\
  while (true) {}\n\
  return { intensity: Math.random() };\n\
};\n\
export default defineScene({ id: \"bad\", params, layers: [field(\"f\", fx)] });\n";

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}

fn run<I, S>(args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .args(args)
        .output()
        .expect("CLI process starts")
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("exit status")
}

fn check_json(path: &Path) -> (Output, Value) {
    let output = run([
        OsStr::new("--json"),
        OsStr::new("scene"),
        OsStr::new("check"),
        path.as_os_str(),
    ]);
    assert!(output.stderr.is_empty(), "json mode keeps stderr empty");
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "one JSON object: {text}");
    let value = serde_json::from_str(&text).unwrap();
    (output, value)
}

fn line_of(source: &str, needle: &str) -> u64 {
    source
        .lines()
        .position(|line| line.contains(needle))
        .map(|index| index as u64 + 1)
        .unwrap()
}

#[test]
fn accepted_scene_reports_its_checked_summary() {
    let fixture = Fixture::new();
    let path = fixture.file("scene.ts", STARFIELD.as_bytes());
    let (output, value) = check_json(&path);
    assert_eq!(code(&output), 0, "{value}");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["command"], "scene.check");
    assert_eq!(value["status"], "ok");
    let result = &value["result"];
    assert_eq!(result["subset"], "ok");
    assert_eq!(result["errors"], 0);
    assert_eq!(result["scene"]["id"], "starfield-ts");
    assert_eq!(
        result["scene"]["parameters"],
        serde_json::json!(["count", "speed", "depth", "color"])
    );
    assert_eq!(
        result["scene"]["presets"],
        serde_json::json!(["ambient", "warp"])
    );
    assert_eq!(result["scene"]["layers"][0]["kind"], "particles");
    assert_eq!(result["scene"]["layers"][0]["capacity"], 20000);
    let roles: Vec<&str> = result["scene"]["programs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|program| program["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        ["particle-spawn", "particle-update", "particle-draw"]
    );
    assert_eq!(
        result["scene"]["programs"][2]["capabilities"],
        serde_json::json!(["pointer"])
    );
}

#[test]
fn accepted_scene_human_output_names_the_scene_and_programs() {
    let fixture = Fixture::new();
    let path = fixture.file("scene.ts", STARFIELD.as_bytes());
    let output = run([OsStr::new("scene"), OsStr::new("check"), path.as_os_str()]);
    assert_eq!(code(&output), 0);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("scene `starfield-ts` passes the TypeScript authoring subset"),
        "{text}"
    );
    assert!(
        text.contains("4 parameters, 2 presets, 1 layer, 3 programs"),
        "{text}"
    );
    assert!(text.contains("stars particle-update"), "{text}");
}

#[test]
fn rejected_scene_reports_coded_diagnostics_with_spans() {
    let fixture = Fixture::new();
    let path = fixture.file("scene.ts", REJECTED.as_bytes());
    let (output, value) = check_json(&path);
    assert_eq!(code(&output), 3, "{value}");
    assert_eq!(value["status"], "error");
    assert_eq!(value["command"], "scene.check");
    assert_eq!(value["error"]["code"], "scene.check-failed");
    assert_eq!(value["error"]["category"], "validation");
    let result = &value["result"];
    assert_eq!(result["subset"], "rejected");
    let diagnostics = result["diagnostics"].as_array().unwrap();
    let find = |code: &str| {
        diagnostics
            .iter()
            .find(|diagnostic| diagnostic["code"] == code)
            .unwrap_or_else(|| panic!("{code} in {diagnostics:#?}"))
    };
    let bound = find("SDK-TS004");
    assert_eq!(bound["severity"], "error");
    assert_eq!(bound["primary"]["line"], line_of(REJECTED, "while (true)"));
    let start = bound["primary"]["start"].as_u64().unwrap() as usize;
    let end = bound["primary"]["end"].as_u64().unwrap() as usize;
    assert_eq!(&REJECTED[start..end], "while (true) {}");
    assert!(bound["help"].is_string());
    let global = find("SDK-TS002");
    assert_eq!(global["primary"]["line"], line_of(REJECTED, "Math.random"));
    assert_eq!(result["errors"].as_u64().unwrap(), diagnostics.len() as u64);
}

#[test]
fn rejected_scene_human_output_renders_source_excerpts_on_stderr() {
    let fixture = Fixture::new();
    let path = fixture.file("scene.ts", REJECTED.as_bytes());
    let output = run([OsStr::new("scene"), OsStr::new("check"), path.as_os_str()]);
    assert_eq!(code(&output), 3);
    assert!(output.stdout.is_empty());
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("error[SDK-TS004]"), "{text}");
    assert!(text.contains("while (true) {}"), "{text}");
    assert!(text.contains("error[SDK-TS002]"), "{text}");
    assert!(
        text.contains("rejected by the TypeScript authoring subset (2 errors)"),
        "{text}"
    );
}

#[test]
fn oversized_source_fails_by_size_with_a_diagnostic() {
    let fixture = Fixture::new();
    let path = fixture.file("scene.ts", &vec![b' '; 512 * 1024 + 1]);
    let (output, value) = check_json(&path);
    assert_eq!(code(&output), 3);
    let diagnostic = &value["result"]["diagnostics"][0];
    assert_eq!(diagnostic["code"], "SDK-TS012");
    assert!(
        diagnostic["message"]
            .as_str()
            .unwrap()
            .contains("source is 524289 bytes; the limit is 524288 bytes")
    );
}

#[test]
fn deeply_nested_source_fails_cleanly_without_overflowing() {
    let fixture = Fixture::new();
    let source = format!(
        "export default {}1{};\n",
        "(".repeat(10_000),
        ")".repeat(10_000)
    );
    let path = fixture.file("scene.ts", source.as_bytes());
    let (output, value) = check_json(&path);
    assert_eq!(code(&output), 3, "{value}");
    assert!(
        !value["result"]["diagnostics"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn invalid_utf8_is_located_at_the_first_bad_byte() {
    let fixture = Fixture::new();
    let mut bytes = b"const a = 1;\nconst b = ".to_vec();
    bytes.push(0xff);
    bytes.extend_from_slice(b";\n");
    let path = fixture.file("scene.ts", &bytes);
    let (output, value) = check_json(&path);
    assert_eq!(code(&output), 3);
    let diagnostic = &value["result"]["diagnostics"][0];
    assert_eq!(diagnostic["code"], "SDK-TS012");
    assert_eq!(diagnostic["primary"]["line"], 2);
    assert_eq!(diagnostic["primary"]["column"], 11);
}

#[test]
fn missing_and_non_regular_sources_map_to_stable_errors() {
    let fixture = Fixture::new();
    let (output, value) = check_json(&fixture.dir.path().join("missing.ts"));
    assert_eq!(code(&output), 8);
    assert_eq!(value["error"]["code"], "cli.io");
    let (output, value) = check_json(fixture.dir.path());
    assert_eq!(code(&output), 3);
    assert_eq!(value["error"]["code"], "cli.validation");
}

#[test]
fn config_is_rejected() {
    let fixture = Fixture::new();
    let path = fixture.file("scene.ts", STARFIELD.as_bytes());
    let output = run([
        OsStr::new("--json"),
        OsStr::new("--config"),
        OsStr::new("settings.toml"),
        OsStr::new("scene"),
        OsStr::new("check"),
        path.as_os_str(),
    ]);
    assert_eq!(code(&output), 4);
}
