//! SDK-009 authoring commands end to end through the real binary: `asciiwall init`, `build`
//! (`--out`, `--check`, `--json`) and `scene test` (`--update`, exact goldens, environment
//! errors), plus snapshots of the human and JSON diagnostics a broken project produces.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

#[path = "../../../crates/ascii-convert/tests/support/synthetic_font.rs"]
#[allow(dead_code)]
mod synthetic_font;

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("font.ttf"),
            synthetic_font::default_repertoire_font(),
        )
        .unwrap();
        Self { dir }
    }

    /// The project directory: its name has a space and a non-ASCII letter.
    fn project(&self) -> PathBuf {
        self.dir.path().join("my scène")
    }

    fn font(&self) -> PathBuf {
        self.dir.path().join("font.ttf")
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

/// Runs with `--json` and returns the single status object.
fn run_json(args: &[&OsStr]) -> (Output, Value) {
    let mut all = vec![OsStr::new("--json")];
    all.extend_from_slice(args);
    let output = run(&all);
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(
        text.lines().count(),
        1,
        "--json prints one status object: {text}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "--json keeps stderr empty: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = serde_json::from_str(&text).unwrap();
    (output, value)
}

fn init(fixture: &Fixture) {
    let (output, value) = run_json(&[
        OsStr::new("init"),
        fixture.project().as_os_str(),
        OsStr::new("--id"),
        OsStr::new("ripple-demo"),
    ]);
    assert_eq!(code(&output), 0, "{value}");
    assert_eq!(value["command"], "init");
}

fn build(project: &Path, extra: &[&OsStr]) -> (Output, Value) {
    let mut args = vec![OsStr::new("build"), project.as_os_str()];
    args.extend_from_slice(extra);
    run_json(&args)
}

fn scene_test(fixture: &Fixture, extra: &[&OsStr]) -> (Output, Value) {
    let (project, font) = (fixture.project(), fixture.font());
    let mut args = vec![
        OsStr::new("scene"),
        OsStr::new("test"),
        project.as_os_str(),
        OsStr::new("--font"),
        font.as_os_str(),
    ];
    args.extend_from_slice(extra);
    run_json(&args)
}

fn edit(path: &Path, from: &str, to: &str) {
    let text = fs::read_to_string(path).unwrap();
    assert!(text.contains(from), "{from:?} not in {}", path.display());
    fs::write(path, text.replacen(from, to, 1)).unwrap();
}

#[test]
fn init_build_and_scene_test_round_trip_on_a_fresh_directory() {
    let fixture = Fixture::new();
    init(&fixture);
    let project = fixture.project();
    for file in [
        "asciiwall.scene.json",
        "src/scene.ts",
        "src/style.css",
        "tests/scene.tests.json",
        "tsconfig.json",
        ".gitignore",
        "README.md",
        "sdk/index.d.ts",
    ] {
        assert!(project.join(file).is_file(), "init wrote {file}");
    }
    // init never overwrites: a second run into the now non-empty directory is a conflict.
    let (output, value) = run_json(&[OsStr::new("init"), project.as_os_str()]);
    assert_eq!(code(&output), 12, "{value}");
    assert_eq!(value["error"]["code"], "init.not-empty");

    // build writes scene.json and its source map, and reports what it compiled.
    let (output, value) = build(&project, &[]);
    assert_eq!(code(&output), 0, "{value}");
    assert_eq!(value["command"], "build");
    let result = &value["result"];
    assert_eq!(result["project"], "ripple-demo");
    assert_eq!(result["written"], true);
    let scene = fs::read(project.join("out/scene.json")).unwrap();
    assert_eq!(result["files"]["scene"]["bytes"], scene.len());
    assert!(project.join("out/scene.map.json").is_file());
    let parsed: Value = serde_json::from_slice(&scene).unwrap();
    assert_eq!(parsed["scene_version"], "1.4");
    assert_eq!(parsed["nodes"][0]["id"], "ripple");

    // A rebuild is byte-identical; --check on an up-to-date output passes without writing.
    let (output, again) = build(&project, &[]);
    assert_eq!(code(&output), 0);
    assert_eq!(
        again["result"]["files"]["scene"]["sha256"],
        result["files"]["scene"]["sha256"]
    );
    assert_eq!(fs::read(project.join("out/scene.json")).unwrap(), scene);
    let (output, checked) = build(&project, &[OsStr::new("--check")]);
    assert_eq!(code(&output), 0, "{checked}");
    assert_eq!(checked["result"]["written"], false);
    assert_eq!(checked["result"]["checked"], true);

    // --out puts the build elsewhere.
    let elsewhere = fixture.dir.path().join("dist");
    let (output, value) = build(&project, &[OsStr::new("--out"), elsewhere.as_os_str()]);
    assert_eq!(code(&output), 0, "{value}");
    assert_eq!(fs::read(elsewhere.join("scene.json")).unwrap(), scene);

    // No goldens yet: every case is reported missing (a test failure, exit 3).
    let (output, value) = scene_test(&fixture, &[]);
    assert_eq!(code(&output), 3, "{value}");
    assert_eq!(value["error"]["code"], "scene.test-failed");
    let statuses: Vec<&Value> = value["result"]["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| &case["status"])
        .collect();
    assert_eq!(statuses, [&json!("missing"), &json!("missing")]);

    // --update records them; a second run passes exactly.
    let (output, value) = scene_test(&fixture, &[OsStr::new("--update")]);
    assert_eq!(code(&output), 0, "{value}");
    assert_eq!(value["command"], "scene.test");
    let golden = fs::read_to_string(project.join("tests/goldens/landscape.txt")).unwrap();
    assert!(golden.starts_with("asciiwall-scene-golden 1\n"));
    assert!(golden.contains("grid 80x30\n"), "640x360 at 8x12 cells");
    assert!(golden.contains("frame 0\n") && golden.contains("frame 30\n"));
    assert!(project.join("tests/goldens/portrait-fast.txt").is_file());
    let (output, value) = scene_test(&fixture, &[]);
    assert_eq!(code(&output), 0, "{value}");
    assert_eq!(value["result"]["passed"], 2);
    assert_eq!(value["result"]["failed"], 0);

    // Recording is deterministic: a second --update writes the same bytes.
    let (output, _) = scene_test(&fixture, &[OsStr::new("--update")]);
    assert_eq!(code(&output), 0);
    assert_eq!(
        fs::read_to_string(project.join("tests/goldens/landscape.txt")).unwrap(),
        golden
    );

    // A visible change fails with the first differing tick and cell.
    edit(&project.join("src/scene.ts"), "r * 6", "r * 9");
    let (output, value) = scene_test(&fixture, &[OsStr::new("--case"), OsStr::new("landscape")]);
    assert_eq!(code(&output), 3, "{value}");
    let case = &value["result"]["cases"][0];
    assert_eq!(case["status"], "fail");
    assert!(case["difference"]["tick"].is_u64(), "{case}");
    assert!(
        case["difference"]["cell"].is_object() || case["difference"]["column"].is_u64(),
        "{case}"
    );

    // An unknown case is a usage error.
    let (output, value) = scene_test(&fixture, &[OsStr::new("--case"), OsStr::new("nope")]);
    assert_eq!(code(&output), 2, "{value}");
}

#[test]
fn check_reports_a_stale_output_without_touching_it() {
    let fixture = Fixture::new();
    init(&fixture);
    let project = fixture.project();
    // Missing output: --check fails and writes nothing.
    let (output, value) = build(&project, &[OsStr::new("--check")]);
    assert_eq!(code(&output), 3, "{value}");
    assert_eq!(value["error"]["code"], "build.check-mismatch");
    assert!(!project.join("out/scene.json").exists());

    let (output, _) = build(&project, &[]);
    assert_eq!(code(&output), 0);
    let before = fs::read(project.join("out/scene.json")).unwrap();
    edit(&project.join("src/style.css"), "--gain: 1;", "--gain: 0.5;");
    let (output, value) = build(&project, &[OsStr::new("--check")]);
    assert_eq!(code(&output), 3, "{value}");
    assert_eq!(value["error"]["code"], "build.check-mismatch");
    assert_eq!(value["error"]["category"], "validation");
    assert!(
        value["result"]["stale"]
            .as_array()
            .is_some_and(|stale| !stale.is_empty()),
        "{value}"
    );
    assert_eq!(fs::read(project.join("out/scene.json")).unwrap(), before);
}

#[test]
fn a_failed_build_never_replaces_the_good_output() {
    let fixture = Fixture::new();
    init(&fixture);
    let project = fixture.project();
    let (output, _) = build(&project, &[]);
    assert_eq!(code(&output), 0);
    let good = fs::read(project.join("out/scene.json")).unwrap();
    let good_map = fs::read(project.join("out/scene.map.json")).unwrap();
    edit(
        &project.join("src/scene.ts"),
        "math.length(c.pos)",
        "math.length(c.pos",
    );
    let (output, value) = build(&project, &[]);
    assert_eq!(code(&output), 3, "{value}");
    assert_eq!(value["error"]["code"], "build.failed");
    assert_eq!(fs::read(project.join("out/scene.json")).unwrap(), good);
    assert_eq!(
        fs::read(project.join("out/scene.map.json")).unwrap(),
        good_map
    );
    let leftovers: Vec<_> = fs::read_dir(project.join("out"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        leftovers.len(),
        2,
        "no temporary files are left: {leftovers:?}"
    );
}

/// SDK-012 regression: a `builtin` layer the engine's node schema rejects fails the build with
/// `SDK-CG004` at the layer and writes nothing, instead of a `scene.json` import refuses.
#[test]
fn a_builtin_layer_the_engine_rejects_fails_the_build() {
    let fixture = Fixture::new();
    init(&fixture);
    let project = fixture.project();
    let script = project.join("src/scene.ts");
    edit(
        &script,
        "import { defineScene, param, field,",
        "import { defineScene, param, field, builtin, group,",
    );
    edit(
        &script,
        r#"layers: [field("ripple", ripple)]"#,
        r#"layers: [group("all", [builtin("sky", "no-such-node", { e: 4 }), field("ripple", ripple)])]"#,
    );
    let (output, value) = build(&project, &[]);
    assert_eq!(code(&output), 3, "{value}");
    assert_eq!(value["error"]["code"], "build.failed");
    let diagnostics = value["result"]["diagnostics"].as_array().unwrap();
    let found = diagnostics
        .iter()
        .find(|diagnostic| diagnostic["code"] == "SDK-CG004")
        .unwrap_or_else(|| panic!("no SDK-CG004 in {value}"));
    let text = fs::read_to_string(&script).unwrap();
    let start = found["primary"]["start"].as_u64().unwrap() as usize;
    let end = found["primary"]["end"].as_u64().unwrap() as usize;
    assert_eq!(
        &text[start..end],
        r#"builtin("sky", "no-such-node", { e: 4 })"#
    );
    assert!(!project.join("out/scene.json").exists());
}

#[test]
fn a_different_font_is_an_environment_error_not_a_diff() {
    let fixture = Fixture::new();
    init(&fixture);
    let (output, _) = scene_test(&fixture, &[OsStr::new("--update")]);
    assert_eq!(code(&output), 0);
    // The same outlines with a different file: another font, another glyph-table fingerprint.
    let mut other = synthetic_font::default_repertoire_font();
    other.extend_from_slice(&[0; 4]);
    let other_path = fixture.dir.path().join("other.ttf");
    fs::write(&other_path, other).unwrap();
    let (output, value) = run_json(&[
        OsStr::new("scene"),
        OsStr::new("test"),
        fixture.project().as_os_str(),
        OsStr::new("--font"),
        other_path.as_os_str(),
    ]);
    assert_eq!(code(&output), 4, "{value}");
    assert_eq!(value["error"]["code"], "scene.test-environment");
    assert_eq!(value["error"]["category"], "capability");
    assert_eq!(value["result"]["environment"], 2);
    assert_eq!(value["result"]["cases"][0]["status"], "environment");
}

/// A field program that reads the forbidden `Math` global: one coded subset error.
const BROKEN_TS: &str = r#"import { defineScene, field, type Cell, type Time, type CellOut } from "@asciiwall/sdk";

const fx = (c: Cell, t: Time): CellOut => {
  return { intensity: Math.random() };
};

export default defineScene({ id: "broken", layers: [field("ripple", fx)] });
"#;

/// A stylesheet with a misspelt property: one coded CSS error.
const BROKEN_CSS: &str = ":root {\n  --gain: 1;\n}\n\n#ripple {\n  colour: red;\n}\n";

/// A fresh project with either the script or the stylesheet broken.
fn broken_project(fixture: &Fixture, script: bool) -> PathBuf {
    init(fixture);
    let project = fixture.project();
    if script {
        fs::write(project.join("src/scene.ts"), BROKEN_TS).unwrap();
    } else {
        fs::write(project.join("src/style.css"), BROKEN_CSS).unwrap();
    }
    project
}

const HUMAN_TS: &str = r#"error[SDK-TS002]: the global `Math` is not available
 --> src/scene.ts:4:23
  |
4 |   return { intensity: Math.random() };
  |                       ^^^^
  |
  = help: use `math` from "@asciiwall/sdk"

ripple-demo: the build failed (1 error); nothing was written
"#;

const HUMAN_CSS: &str = "error[SDK-CSS006]: property `colour` is not supported
 --> src/style.css:6:3
  |
6 |   colour: red;
  |   ^^^^^^

ripple-demo: the build failed (1 error); nothing was written
";

#[test]
fn diagnostics_snapshot_human() {
    for (script, snapshot) in [(true, HUMAN_TS), (false, HUMAN_CSS)] {
        let fixture = Fixture::new();
        let project = broken_project(&fixture, script);
        let output = run([OsStr::new("build"), project.as_os_str()]);
        assert_eq!(code(&output), 3);
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr, snapshot, "human diagnostics changed:\n{stderr}");
        assert!(
            !project.join("out").exists(),
            "a failed build writes nothing"
        );
    }
}

#[test]
fn diagnostics_snapshot_json() {
    for (script, snapshot) in [(true, JSON_TS), (false, JSON_CSS)] {
        let fixture = Fixture::new();
        let project = broken_project(&fixture, script);
        let (output, value) = build(&project, &[]);
        assert_eq!(code(&output), 3);
        let mut expected: Value = serde_json::from_str(snapshot).unwrap();
        // The error message is the human rendering, pinned by the human snapshot.
        expected["error"]["message"] =
            json!((if script { HUMAN_TS } else { HUMAN_CSS }).trim_end());
        // Byte offsets are checked against the source text itself.
        let (source, token) = if script {
            (BROKEN_TS, "Math")
        } else {
            (BROKEN_CSS, "colour")
        };
        let start = source.find(token).unwrap();
        let primary = &mut expected["result"]["diagnostics"][0]["primary"];
        primary["start"] = json!(start);
        primary["end"] = json!(start + token.len());
        assert_eq!(
            value,
            expected,
            "JSON diagnostics changed:\n{}",
            serde_json::to_string_pretty(&value).unwrap()
        );
    }
}

const JSON_TS: &str = r#"{
  "schema_version": 1,
  "command": "build",
  "status": "error",
  "error": { "category": "validation", "code": "build.failed", "message": "", "retryable": false },
  "result": {
    "project": "ripple-demo",
    "errors": 1,
    "warnings": 0,
    "diagnostics": [
      {
        "code": "SDK-TS002",
        "severity": "error",
        "message": "the global `Math` is not available",
        "file": "src/scene.ts",
        "primary": { "start": 0, "end": 0, "line": 4, "column": 23, "end_line": 4, "end_column": 27, "message": "" },
        "secondary": [],
        "notes": [],
        "help": "use `math` from \"@asciiwall/sdk\""
      }
    ]
  }
}"#;

const JSON_CSS: &str = r#"{
  "schema_version": 1,
  "command": "build",
  "status": "error",
  "error": { "category": "validation", "code": "build.failed", "message": "", "retryable": false },
  "result": {
    "project": "ripple-demo",
    "errors": 1,
    "warnings": 0,
    "diagnostics": [
      {
        "code": "SDK-CSS006",
        "severity": "error",
        "message": "property `colour` is not supported",
        "file": "src/style.css",
        "primary": { "start": 0, "end": 0, "line": 6, "column": 3, "end_line": 6, "end_column": 9, "message": "" },
        "secondary": [],
        "notes": [],
        "help": null
      }
    ]
  }
}"#;

// ---------------------------------------------------------------------------------------------
// SDK-010: `package pack <project>`, `package validate`, `package import` and
// `build --check --reproduce`, on a copy of the starfield TS+CSS example.
// ---------------------------------------------------------------------------------------------

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A private copy of `examples/scenes/starfield-ts` inside the fixture.
fn starfield(fixture: &Fixture) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/scenes/starfield-ts");
    let project = fixture.dir.path().join("star field");
    copy_tree(&source, &project);
    project
}

fn pack(project: &Path, archive: &Path) -> (Output, Value) {
    run_json(&[
        OsStr::new("package"),
        OsStr::new("pack"),
        project.as_os_str(),
        OsStr::new("--output"),
        archive.as_os_str(),
    ])
}

fn reproduce(project: &Path, archive: &Path) -> (Output, Value) {
    build(
        project,
        &[
            OsStr::new("--check"),
            OsStr::new("--reproduce"),
            archive.as_os_str(),
        ],
    )
}

#[test]
fn package_pack_validate_import_round_trip_of_the_starfield_example() {
    let fixture = Fixture::new();
    let project = starfield(&fixture);
    let archive = fixture.dir.path().join("starfield.asciiwall");

    let (output, value) = pack(&project, &archive);
    assert_eq!(code(&output), 0, "{value}");
    let result = &value["result"];
    assert_eq!(result["build"]["project"], "starfield-ts");
    assert_eq!(result["build"]["compiler"], "ascii-author");
    assert_eq!(result["build"]["programs"], 3);
    assert_eq!(result["build"]["features"], json!(["scene-program-v1"]));
    assert_eq!(result["build"]["capabilities"], json!(["pointer"]));
    let scene_sha = result["build"]["scene_sha256"].as_str().unwrap().to_owned();
    // The packed scene is the checked-in build output, byte for byte.
    let checked_in = fs::read(project.join("out/scene.json")).unwrap();
    assert_eq!(scene_sha, sha256(&checked_in));

    let (output, value) = run_json(&[
        OsStr::new("package"),
        OsStr::new("validate"),
        archive.as_os_str(),
    ]);
    assert_eq!(code(&output), 0, "{value}");

    let data = fixture.dir.path().join("data");
    let (output, value) = run_json(&[
        OsStr::new("--data-root"),
        data.as_os_str(),
        OsStr::new("package"),
        OsStr::new("import"),
        archive.as_os_str(),
    ]);
    assert_eq!(code(&output), 0, "{value}");
    let text = value.to_string();
    assert!(
        text.contains("org.asciiwall.examples.starfield-ts"),
        "{text}"
    );
    // Only the compiled scene, the images and the licence were installed.
    let mut installed = Vec::new();
    let mut stack = vec![data.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                installed.push(path);
            }
        }
    }
    assert!(
        installed.iter().any(|path| path.ends_with("scene.json")),
        "{installed:?}"
    );
    for path in &installed {
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(
            !name.ends_with(".ts") && !name.ends_with(".css") && !name.ends_with(".map.json"),
            "{path:?}"
        );
    }

    // A clean rebuild reproduces the packed scene.
    let (output, value) = reproduce(&project, &archive);
    assert_eq!(code(&output), 0, "{value}");
    assert_eq!(value["result"]["match"], true);
    assert_eq!(value["result"]["packed"]["sha256"], json!(scene_sha));
}

#[test]
fn package_reproduce_fails_on_a_one_byte_source_edit() {
    let fixture = Fixture::new();
    let project = starfield(&fixture);
    let archive = fixture.dir.path().join("starfield.asciiwall");
    let (output, value) = pack(&project, &archive);
    assert_eq!(code(&output), 0, "{value}");

    // One byte: the parallax constant 0.04 becomes 0.05.
    edit(
        &project.join("src/scene.ts"),
        "const PARALLAX = 0.04;",
        "const PARALLAX = 0.05;",
    );
    let (output, value) = reproduce(&project, &archive);
    assert_eq!(code(&output), 3, "{value}");
    assert_eq!(value["error"]["code"], "build.reproduce-mismatch");
    let result = &value["result"];
    assert_eq!(result["match"], false);
    assert_ne!(result["packed"]["sha256"], result["rebuilt"]["sha256"]);
    assert_eq!(
        result["packed"]["compiler_version"],
        result["rebuilt"]["compiler_version"]
    );
    // The first difference is in the draw program's constant pool.
    let pointer = result["first_scene_difference"].as_str().unwrap();
    assert!(pointer.starts_with("/programs/2/consts/"), "{pointer}");

    // Reverting the byte reproduces again.
    edit(
        &project.join("src/scene.ts"),
        "const PARALLAX = 0.05;",
        "const PARALLAX = 0.04;",
    );
    let (output, value) = reproduce(&project, &archive);
    assert_eq!(code(&output), 0, "{value}");
}

#[test]
fn package_pack_refuses_typescript_css_and_source_maps_with_clear_messages() {
    let fixture = Fixture::new();
    let project = starfield(&fixture);
    let map = fs::read(project.join("out/scene.map.json")).unwrap();
    let cases: [(&str, &[u8], &str); 6] = [
        ("scene.ts", b"export {};\n", "scene.ts: a TypeScript source"),
        (
            "extra/style.css",
            b":root {}\n",
            "extra/style.css: a CSS stylesheet",
        ),
        ("scene.map.json", &map, "scene.map.json: a scene source map"),
        // A source map renamed to an innocent name is recognised by its content.
        (
            "data/extra.json",
            &map,
            "data/extra.json: a scene source map",
        ),
        ("src/notes.txt", b"notes\n", "src/notes.txt: "),
        (
            "lib/view.tsx",
            b"export {};\n",
            "lib/view.tsx: a TypeScript source",
        ),
    ];
    for (index, (path, bytes, expected)) in cases.into_iter().enumerate() {
        let file = project.join("package").join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        let archive = fixture
            .dir
            .path()
            .join(format!("refused-{index}.asciiwall"));
        let (output, value) = pack(&project, &archive);
        assert_eq!(code(&output), 3, "{path}: {value}");
        assert_eq!(value["error"]["code"], "package.authoring-input", "{path}");
        let message = value["error"]["message"].as_str().unwrap();
        assert!(message.starts_with(expected), "{path}: {message}");
        assert!(message.contains("never packaged"), "{path}: {message}");
        assert!(!archive.exists(), "{path}: no archive is written");
        fs::remove_file(&file).unwrap();
    }
    // With the inputs gone the same project packs.
    let archive = fixture.dir.path().join("clean.asciiwall");
    let (output, value) = pack(&project, &archive);
    assert_eq!(code(&output), 0, "{value}");
}

#[test]
fn package_validate_names_a_tampered_program() {
    let fixture = Fixture::new();
    let project = starfield(&fixture);
    // A plain package directory (no project): the descriptor, the images, and a compiled scene
    // whose update program was edited by hand to add a boolean register.
    let dir = fixture.dir.path().join("tampered");
    copy_tree(&project.join("package"), &dir);
    let mut scene: Value =
        serde_json::from_slice(&fs::read(project.join("out/scene.json")).unwrap()).unwrap();
    let ops = scene["programs"][1]["ops"].as_array_mut().unwrap();
    assert_eq!(ops[0], json!(["ld.pointer", 4, "down"]));
    ops.insert(1, json!(["add.fx", 11, 4, 4]));
    fs::write(
        dir.join("scene.json"),
        serde_json::to_vec_pretty(&scene).unwrap(),
    )
    .unwrap();
    let mut descriptor: Value =
        serde_json::from_slice(&fs::read(dir.join("manifest.source.json")).unwrap()).unwrap();
    descriptor["source"] = json!({ "kind": "scene", "path": "scene.json" });
    descriptor["engine"]["features_required"] = json!(["scene-v1", "scene-program-v1"]);
    descriptor["capabilities"]["optional"] = json!(["pointer-position"]);
    fs::write(
        dir.join("manifest.source.json"),
        serde_json::to_vec_pretty(&descriptor).unwrap(),
    )
    .unwrap();

    let archive = fixture.dir.path().join("tampered.asciiwall");
    let (output, value) = pack(&dir, &archive);
    assert_eq!(code(&output), 3, "{value}");
    assert_eq!(value["error"]["code"], "package.program-rejected");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.contains("program `stars-update`"), "{message}");
    assert!(message.contains("type-mismatch"), "{message}");
    assert!(!archive.exists());
}

/// SDK-011 acceptance: `asciiwall scene test` passes for every example against its committed
/// goldens (the test files name the repository's synthetic font), and `build --check` finds
/// the committed `out/` files current.
#[test]
fn examples_pass_scene_test_and_build_check() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/scenes");
    for name in ["starfield-ts", "responsive-rings", "clock-overlay"] {
        let project = examples.join(name);
        let (output, value) =
            run_json(&[OsStr::new("scene"), OsStr::new("test"), project.as_os_str()]);
        assert_eq!(code(&output), 0, "{name}: {value}");
        let result = &value["result"];
        assert_eq!(result["failed"], 0, "{name}");
        assert_eq!(result["environment"], 0, "{name}");
        let cases = result["cases"].as_array().unwrap();
        for viewport in ["1920x1080", "3440x1440", "1080x1920"] {
            assert!(
                cases
                    .iter()
                    .any(|case| case["viewport"] == viewport && case["status"] == "pass"),
                "{name}: no passing case at {viewport}"
            );
        }
        let (output, value) = build(&project, &[OsStr::new("--check")]);
        assert_eq!(code(&output), 0, "{name}: {value}");
    }
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
