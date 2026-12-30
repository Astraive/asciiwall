//! SDK-013: the creator and reviewer documentation is executed, not just read.
//!
//! The pages under test are `docs/engine/authoring-guide.md` and
//! `docs/security/scene-program-review-checklist.md`. Fenced blocks whose info string carries a
//! `doctest:<action>` tag are run against the real `asciiwall` binary in a private sandbox:
//!
//! | Tag | Meaning |
//! | --- | --- |
//! | `doctest:file=<path>` | write the block to `<path>` in the walkthrough sandbox |
//! | `doctest:edit=<path>` | replace the first occurrence of the `from:` line with the `to:` line |
//! | `doctest:copy` | each line `SRC => DST` copies a repository file into the sandbox |
//! | `doctest:run` | each line is an `asciiwall` command run in the sandbox; `# exit=N` states the expected exit code (default 0) |
//! | `doctest:output` | the block must appear in the output of the last command; build destinations use `/` in examples |
//! | `doctest:ok`, `doctest:error=CODE[,CODE]` | a whole module (`ts`) or stylesheet (`css`) built alone |
//! | `doctest:stmt-ok`, `doctest:stmt-error=CODE` | statements placed in the body of a field program |
//! | `doctest:pair` | a stylesheet checked together with the `ts` block just before it |
//!
//! Beyond the blocks, the tests keep the tables honest: every diagnostic code, every program
//! limit and every SDK function cost named in the pages is compared with the compiler's own
//! registry, every `SDK-` code of the compiler is documented, and every repository path the
//! pages name exists.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use ascii_author::Code;
use ascii_author::sdk_surface::{self, CostClass};
use ascii_program::limits;
use serde_json::Value;

#[path = "../../../crates/ascii-convert/tests/support/synthetic_font.rs"]
#[allow(dead_code)]
mod synthetic_font;

const GUIDE: &str = "docs/engine/authoring-guide.md";
const CHECKLIST: &str = "docs/security/scene-program-review-checklist.md";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_doc(path: &str) -> String {
    let text =
        fs::read_to_string(root().join(path)).unwrap_or_else(|error| panic!("{path}: {error}"));
    text.replace("\r\n", "\n")
}

// ---------------------------------------------------------------------------------------------
// Block extraction
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
struct Block {
    doc: &'static str,
    /// 1-based line of the opening fence.
    line: usize,
    lang: String,
    action: Option<String>,
    body: String,
}

impl Block {
    fn at(&self) -> String {
        format!("{}:{}", self.doc, self.line)
    }
}

fn blocks(doc: &'static str, text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut open: Option<Block> = None;
    for (index, line) in text.lines().enumerate() {
        if let Some(block) = open.as_mut() {
            if line.trim_end() == "```" {
                out.push(open.take().unwrap());
            } else {
                block.body.push_str(line);
                block.body.push('\n');
            }
        } else if let Some(info) = line.strip_prefix("```") {
            let mut words = info.split_whitespace();
            let lang = words.next().unwrap_or("").to_owned();
            let action = words
                .find_map(|word| word.strip_prefix("doctest:"))
                .map(str::to_owned);
            open = Some(Block {
                doc,
                line: index + 1,
                lang,
                action,
                body: String::new(),
            });
        }
    }
    assert!(open.is_none(), "{doc}: unterminated code fence");
    out
}

fn tagged(doc: &'static str) -> Vec<Block> {
    blocks(doc, &read_doc(doc))
        .into_iter()
        .filter(|block| block.action.is_some())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Running the binary
// ---------------------------------------------------------------------------------------------

fn asciiwall(cwd: &Path, args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("CLI process starts")
}

fn combined(output: &Output) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    text.push_str(&String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"));
    text
}

/// Splits a command line into words; double quotes group words.
fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut any = false;
    for ch in line.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut current));
                    any = false;
                }
            }
            c => {
                current.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(current);
    }
    out
}

fn codes_of(json: &Value) -> BTreeSet<String> {
    json["result"]["diagnostics"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|d| d["code"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Stand-alone snippets
// ---------------------------------------------------------------------------------------------

/// A scene that exercises every layer kind and overlay widget, so stylesheet snippets can target
/// `#pulse`, `#stars`, `#backdrop`, `#sky`, `#glow`, `#hud`, `.card`, `.label`, `.time`.
const SHOWCASE_TS: &str = r##"import { defineScene, param, field, particles, overlay, builtin, group, vec2, css, math, type Cell, type Time, type Params, type CellOut, type Rng, type StepCtx, type DrawCtx } from "@asciiwall/sdk";

const params = {
  speed: param.number({ default: 1, min: 0, max: 4, step: 0.25, label: "Speed" }),
  count: param.int({ default: 64, min: 1, max: 64, label: "Motes" }),
};

interface Mote { x: number; y: number }

const pulse = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  return { intensity: math.sin(math.length(c.pos) * 6 - t.cycle(4) * math.TAU * p.speed) * 0.5 + 0.5 };
};

const glow = (c: Cell): CellOut => ({ intensity: math.clamp(1 - math.length(c.pos), 0, 1) });

function spawn(_slot: int, rng: Rng): Mote {
  return { x: rng.range(-1, 1), y: rng.range(-1, 1) };
}

function update(m: Mote, ctx: StepCtx): Mote | null {
  if (m.y > 1) {
    return null;
  }
  return { x: m.x, y: m.y + ctx.dt * 0.1 };
}

function draw(m: Mote, _ctx: DrawCtx) {
  return { pos: vec2(m.x, m.y), intensity: 1 };
}

export default defineScene({
  id: "showcase",
  params,
  layers: [
    field("pulse", pulse),
    particles<Mote>("stars", { capacity: 64, active: (p) => p.count, emit: { perStepMax: 8 }, spawn, update, draw }),
    group("backdrop", [builtin("sky", "noise-field", { scale: 0.4, speed: 0.2, color: "#10203aff" }), field("glow", glow, { class: ["soft"] })]),
    overlay("hud", (o) => o.box({ class: ["card"] }, [o.text("asciiwall", { class: ["label"] }), o.clock({ format: "HH:mm", class: ["time"] })])),
  ],
});
"##;

/// A module around statements: the statements sit in the body of a field program.
fn statement_module(statements: &str) -> String {
    let mut body = String::new();
    for line in statements.lines() {
        body.push_str("  ");
        body.push_str(line);
        body.push('\n');
    }
    format!(
        "import {{ defineScene, field, math, css, color, glyph, noise, rand, range, num, int, vec2, vec3, type Cell, type Time, type CellOut }} from \"@asciiwall/sdk\";\n\
         \n\
         const shade = (c: Cell, t: Time): CellOut => {{\n{body}  return {{ intensity: 0.5 }};\n}};\n\
         \n\
         export default defineScene({{ id: \"snippet\", layers: [field(\"shade\", shade)] }});\n"
    )
}

/// A project written by `asciiwall init`, created once and copied for every snippet.
fn template() -> &'static Path {
    static TEMPLATE: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    let (_, path) = TEMPLATE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let init = asciiwall(
            dir.path(),
            &[
                "init".into(),
                "snippet".into(),
                "--id".into(),
                "snippet".into(),
            ],
        );
        assert_eq!(init.status.code(), Some(0), "{}", combined(&init));
        let path = dir.path().join("snippet");
        (dir, path)
    });
    path
}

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

struct Built {
    exit: i32,
    codes: BTreeSet<String>,
    /// The JSON diagnostics, for failure messages.
    detail: String,
    /// The human rendering of a second, non-JSON build, when asked for.
    human: Option<String>,
}

/// Builds `script` and `style` in a copy of a fresh `init` project.
fn build_alone(script: &str, style: &str, human: bool) -> Built {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("snippet");
    copy_tree(template(), &project);
    fs::write(project.join("src/scene.ts"), script).unwrap();
    fs::write(project.join("src/style.css"), style).unwrap();
    let output = asciiwall(
        dir.path(),
        &["--json".into(), "build".into(), "snippet".into()],
    );
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let json: Value = serde_json::from_str(text.lines().next().unwrap_or("{}"))
        .unwrap_or_else(|error| panic!("not JSON ({error}): {text}\n{}", combined(&output)));
    let human =
        human.then(|| combined(&asciiwall(dir.path(), &["build".into(), "snippet".into()])));
    Built {
        exit: output.status.code().unwrap_or(-1),
        codes: codes_of(&json),
        detail: serde_json::to_string_pretty(&json["result"]["diagnostics"]).unwrap(),
        human,
    }
}

fn check_expectation(block: &Block, built: &Built, action: &str) {
    let (exit, codes, detail) = (built.exit, &built.codes, &built.detail);
    let at = block.at();
    if matches!(action, "ok" | "stmt-ok") {
        assert_eq!(exit, 0, "{at}: expected the build to succeed\n{detail}");
        return;
    }
    let expected = action
        .strip_prefix("error=")
        .or_else(|| action.strip_prefix("stmt-error="))
        .unwrap_or_else(|| panic!("{at}: unknown action `{action}`"));
    assert_eq!(exit, 3, "{at}: expected a failed build (exit 3)\n{detail}");
    for code in expected.split(',') {
        assert!(
            codes.contains(code),
            "{at}: expected {code}, got {codes:?}\n{detail}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The walkthrough and the snippets
// ---------------------------------------------------------------------------------------------

struct Walkthrough {
    dir: tempfile::TempDir,
    last: Option<(String, Output)>,
}

impl Walkthrough {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // The synthetic font keeps goldens identical on every machine; see `run` below.
        fs::write(
            dir.path().join("font.ttf"),
            synthetic_font::default_repertoire_font(),
        )
        .unwrap();
        Self { dir, last: None }
    }

    fn path(&self, relative: &str) -> PathBuf {
        assert!(
            !relative.starts_with('/') && !relative.contains(".."),
            "sandbox path escapes: {relative}"
        );
        self.dir.path().join(relative)
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn run(&mut self, block: &Block, line: &str) {
        let (command, expected) = match line.split_once("# exit=") {
            Some((command, code)) => (command.trim(), code.trim().parse::<i32>().unwrap()),
            None => (line.trim(), 0),
        };
        let mut args = words(command);
        assert_eq!(
            args.first().map(String::as_str),
            Some("asciiwall"),
            "{}: only `asciiwall` commands run: {line}",
            block.at()
        );
        args.remove(0);
        // `scene test` reads Consolas on Windows when no font is named. The tests substitute the
        // repository's synthetic font so recorded goldens are machine independent; the guide
        // says so next to the command.
        if args.starts_with(&["scene".to_owned(), "test".to_owned()])
            && !args.iter().any(|arg| arg == "--font")
        {
            args.push("--font".into());
            args.push("font.ttf".into());
        }
        let output = asciiwall(self.dir.path(), &args);
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{}: `{command}` exited with {:?}\n{}",
            block.at(),
            output.status.code(),
            combined(&output)
        );
        self.last = Some((command.to_owned(), output));
    }

    fn apply(&mut self, block: &Block, action: &str) {
        match action {
            _ if action.starts_with("file=") => {
                self.write(&action["file=".len()..], &block.body);
            }
            _ if action.starts_with("edit=") => {
                let path = self.path(&action["edit=".len()..]);
                let from = block.body.lines().find_map(|l| l.strip_prefix("from: "));
                let to = block.body.lines().find_map(|l| l.strip_prefix("to: "));
                let (Some(from), Some(to)) = (from, to) else {
                    panic!(
                        "{}: an edit block needs `from:` and `to:` lines",
                        block.at()
                    );
                };
                let text = fs::read_to_string(&path).unwrap();
                assert!(
                    text.contains(from),
                    "{}: `{from}` is not in the file",
                    block.at()
                );
                fs::write(&path, text.replacen(from, to, 1)).unwrap();
            }
            "copy" => {
                for line in block.body.lines().filter(|line| !line.trim().is_empty()) {
                    let (from, to) = line
                        .split_once("=>")
                        .unwrap_or_else(|| panic!("{}: expected `SRC => DST`", block.at()));
                    let from = root().join(from.trim());
                    let target = self.path(to.trim());
                    fs::create_dir_all(target.parent().unwrap()).unwrap();
                    fs::copy(&from, &target).unwrap_or_else(|error| {
                        panic!("{}: {}: {error}", block.at(), from.display())
                    });
                }
            }
            "run" => {
                for line in block.body.lines().filter(|line| !line.trim().is_empty()) {
                    self.run(block, line);
                }
            }
            "output" => {
                let (command, output) = self
                    .last
                    .as_ref()
                    .unwrap_or_else(|| panic!("{}: no command ran before this output", block.at()));
                let text = combined(output);
                let want = block.body.trim_end();
                // A successful build prints a native destination path. Keep the documented
                // path exact apart from separators, and never normalize diagnostics or JSON.
                let windows_build_path_matches = cfg!(windows)
                    && command.starts_with("asciiwall build ")
                    && output.status.success()
                    && (want.starts_with("built `")
                        || want.contains(" matches a fresh build of `"))
                    && String::from_utf8_lossy(&output.stdout)
                        .replace('\\', "/")
                        .contains(want);
                assert!(
                    text.contains(want) || windows_build_path_matches,
                    "{}: the output of `{command}` does not contain the documented text.\n--- documented\n{want}\n--- actual\n{text}",
                    block.at()
                );
            }
            other => panic!("{}: unknown action `{other}`", block.at()),
        }
    }
}

/// A stand-alone build whose result is checked after the walkthrough has run.
struct Job {
    block: Block,
    script: String,
    style: String,
    /// A following `doctest:output` block, checked against the human rendering.
    output: Option<Block>,
}

fn run_job(job: &Job) {
    let action = job.block.action.clone().unwrap();
    let built = build_alone(&job.script, &job.style, job.output.is_some());
    check_expectation(&job.block, &built, &action);
    if let Some(output) = &job.output {
        let text = built.human.as_deref().unwrap();
        let want = output.body.trim_end();
        assert!(
            text.contains(want),
            "{}: the build of the snippet at {} does not print the documented text.\n--- documented\n{want}\n--- actual\n{text}",
            output.at(),
            job.block.at()
        );
    }
}

fn run_document(doc: &'static str) -> usize {
    let mut walkthrough = Walkthrough::new();
    let mut jobs: Vec<Job> = Vec::new();
    let mut executed = 0;
    let mut all = tagged(doc).into_iter().peekable();
    while let Some(block) = all.next() {
        let action = block.action.clone().unwrap();
        executed += 1;
        let job = match (block.lang.as_str(), action.as_str()) {
            ("ts", a) if a.starts_with("stmt-") => {
                Some((statement_module(&block.body), String::new()))
            }
            ("ts", a) if a == "ok" || a.starts_with("error=") => {
                // A `pair` stylesheet directly after the module is built with it.
                let style = match all.peek() {
                    Some(next) if next.action.as_deref() == Some("pair") => {
                        executed += 1;
                        all.next().unwrap().body
                    }
                    _ => String::new(),
                };
                Some((block.body.clone(), style))
            }
            ("css", a) if a == "ok" || a.starts_with("error=") => {
                Some((SHOWCASE_TS.to_owned(), block.body.clone()))
            }
            _ => None,
        };
        match job {
            Some((script, style)) => {
                let output = match all.peek() {
                    Some(next) if next.action.as_deref() == Some("output") => {
                        executed += 1;
                        all.next()
                    }
                    _ => None,
                };
                jobs.push(Job {
                    block,
                    script,
                    style,
                    output,
                });
            }
            None => walkthrough.apply(&block, &action),
        }
    }
    // The snippets are independent of each other and of the walkthrough, so they run in parallel.
    let workers = std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .min(6);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let Some(job) = jobs.get(index) else { break };
                        run_job(job);
                    }
                })
            })
            .collect();
        for handle in handles {
            if let Err(panic) = handle.join() {
                std::panic::resume_unwind(panic);
            }
        }
    });
    executed
}

#[test]
fn the_guide_blocks_run_as_written() {
    let executed = run_document(GUIDE);
    assert!(
        executed >= 60,
        "the guide documents too little: {executed} blocks ran"
    );
}

#[test]
fn the_reviewer_checklist_blocks_run_as_written() {
    let executed = run_document(CHECKLIST);
    assert!(executed >= 3, "the checklist ran {executed} blocks");
}

// ---------------------------------------------------------------------------------------------
// Tables that must agree with the compiler
// ---------------------------------------------------------------------------------------------

/// The `| \`SDK-XXX###\` |` code cells of a page.
fn documented_codes(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for line in text.lines().filter(|line| line.starts_with('|')) {
        let first = line
            .trim_start_matches('|')
            .split('|')
            .next()
            .unwrap_or("")
            .trim();
        if let Some(code) = first.strip_prefix('`').and_then(|c| c.strip_suffix('`'))
            && code.starts_with("SDK-")
        {
            found.insert(code.to_owned());
        }
    }
    found
}

#[test]
fn every_compiler_diagnostic_code_is_documented_and_every_documented_code_exists() {
    let guide = read_doc(GUIDE);
    let documented = documented_codes(&guide);
    let real: BTreeSet<String> = Code::ALL
        .iter()
        .map(|code| code.as_str().to_owned())
        .collect();
    let missing: Vec<_> = real.difference(&documented).collect();
    assert!(
        missing.is_empty(),
        "codes missing from the guide's tables: {missing:?}"
    );
    let unknown: Vec<_> = documented.difference(&real).collect();
    assert!(
        unknown.is_empty(),
        "the guide documents codes that do not exist: {unknown:?}"
    );
    // Any other mention in either page must also be a real code.
    for doc in [GUIDE, CHECKLIST] {
        let text = read_doc(doc);
        for (start, _) in text.match_indices("SDK-") {
            let rest = &text[start..];
            let end = rest
                .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-'))
                .unwrap_or(rest.len());
            let word = &rest[..end];
            let is_code = word
                .trim_start_matches("SDK-")
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_digit())
                && word
                    .trim_start_matches("SDK-")
                    .starts_with(|c: char| c.is_ascii_uppercase());
            if is_code && !word.starts_with("SDK-0") {
                assert!(
                    real.contains(word),
                    "{doc} mentions {word}, which is not a diagnostic code"
                );
            }
        }
    }
}

/// Every code that the page promises with a snippet is exercised by it: the codes in a table row
/// whose last cell says `example` must be the target of an `error=` block, and the other codes
/// must say where they are tested.
#[test]
fn codes_without_an_inline_example_name_their_evidence() {
    let guide = read_doc(GUIDE);
    let demonstrated: BTreeSet<String> = tagged(GUIDE)
        .iter()
        .filter_map(|block| {
            let action = block.action.as_deref()?;
            action
                .strip_prefix("error=")
                .or_else(|| action.strip_prefix("stmt-error="))
        })
        .flat_map(|list| list.split(',').map(str::to_owned).collect::<Vec<_>>())
        .collect();
    for line in guide.lines().filter(|line| line.starts_with('|')) {
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        let Some(code) = cells
            .first()
            .and_then(|c| c.strip_prefix('`'))
            .and_then(|c| c.strip_suffix('`'))
            .filter(|c| c.starts_with("SDK-"))
        else {
            continue;
        };
        let last = cells.last().copied().unwrap_or("");
        if last.starts_with("Example") {
            assert!(
                demonstrated.contains(code),
                "{code} claims an example but no `doctest:error={code}` block exists"
            );
        } else {
            assert!(
                last.starts_with("Tested in"),
                "{code}: the last cell must start with `Example` or `Tested in`, found `{last}`"
            );
        }
    }
}

fn cost_text(cost: CostClass) -> String {
    match cost {
        CostClass::CompileTime => "compile time".to_owned(),
        CostClass::Fixed(units) => units.to_string(),
        CostClass::PerOctave(units) => format!("{units} per octave"),
    }
}

#[test]
fn the_cost_class_table_lists_every_sdk_function_with_its_real_cost() {
    let guide = read_doc(GUIDE);
    let mut listed: BTreeMap<String, String> = BTreeMap::new();
    let mut in_table = false;
    let mut started = false;
    for line in guide.lines() {
        if line.contains("<!-- doctest:costs -->") {
            in_table = true;
            continue;
        }
        if in_table && !line.starts_with('|') {
            if started {
                break;
            }
            continue;
        }
        started |= in_table;
        if !in_table || line.starts_with("| ---") || line.starts_with("| Work units") {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        assert_eq!(cells.len(), 2, "bad cost row: {line}");
        for name in cells[1].split(',').map(str::trim) {
            let name = name.trim_matches('`');
            assert!(
                listed
                    .insert(name.to_owned(), cells[0].to_owned())
                    .is_none(),
                "{name} is listed twice"
            );
        }
    }
    if listed.is_empty() {
        let mut by_cost: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for function in sdk_surface::FUNCTIONS {
            by_cost
                .entry(cost_text(function.cost()))
                .or_default()
                .push(format!("`{}`", function.path));
        }
        for constant in sdk_surface::CONSTANTS {
            by_cost
                .entry("compile time".to_owned())
                .or_default()
                .push(format!("`{}`", constant.path));
        }
        let mut table = String::new();
        for (cost, names) in &by_cost {
            table.push_str(&format!("| {cost} | {} |\n", names.join(", ")));
        }
        panic!("no cost table found; the registry gives:\n{table}");
    }
    for function in sdk_surface::FUNCTIONS {
        let documented = listed
            .remove(function.path)
            .unwrap_or_else(|| panic!("the cost table does not list `{}`", function.path));
        assert_eq!(
            documented,
            cost_text(function.cost()),
            "cost of `{}` differs from the compiler's registry",
            function.path
        );
    }
    for constant in sdk_surface::CONSTANTS {
        let documented = listed
            .remove(constant.path)
            .unwrap_or_else(|| panic!("the cost table does not list `{}`", constant.path));
        assert_eq!(documented, "compile time", "{}", constant.path);
    }
    assert!(
        listed.is_empty(),
        "the cost table lists names the SDK does not have: {listed:?}"
    );
}

#[test]
fn every_context_read_costs_what_the_guide_says() {
    // The guide states: "reading a context member costs 1 work unit".
    for member in sdk_surface::MEMBERS {
        match member.cost() {
            CostClass::Fixed(1) | CostClass::CompileTime => {}
            other => panic!("member `{}` costs {other:?}; update the guide", member.name),
        }
    }
}

#[test]
fn the_limits_table_matches_the_engine_constants() {
    let table: &[(&str, u64)] = &[
        ("MAX_PROGRAMS", limits::MAX_PROGRAMS as u64),
        ("MAX_OPS_PER_PROGRAM", limits::MAX_OPS_PER_PROGRAM as u64),
        ("MAX_OPS_PER_SCENE", limits::MAX_OPS_PER_SCENE as u64),
        ("MAX_REGISTERS", limits::MAX_REGISTERS as u64),
        ("MAX_CONSTANTS", limits::MAX_CONSTANTS as u64),
        ("MAX_LOOP_NESTING", limits::MAX_LOOP_NESTING as u64),
        ("MAX_TRIP_PRODUCT", u64::from(limits::MAX_TRIP_PRODUCT)),
        ("MAX_STATIC_COST", u64::from(limits::MAX_STATIC_COST)),
        (
            "MAX_PARTICLE_CAPACITY",
            u64::from(limits::MAX_PARTICLE_CAPACITY),
        ),
        (
            "MAX_TOTAL_PARTICLE_CAPACITY",
            u64::from(limits::MAX_TOTAL_PARTICLE_CAPACITY),
        ),
        ("MAX_STATE_FIELDS", limits::MAX_STATE_FIELDS as u64),
        ("MAX_PROGRAM_MEMORY_BYTES", limits::MAX_PROGRAM_MEMORY_BYTES),
        ("MAX_FRAME_WORK_UNITS", limits::MAX_FRAME_WORK_UNITS),
        ("MAX_PARAMS", limits::MAX_PARAMS as u64),
        (
            "MAX_CUSTOM_PROPERTIES",
            limits::MAX_CUSTOM_PROPERTIES as u64,
        ),
        ("MAX_STYLE_RULES", limits::MAX_STYLE_RULES as u64),
        ("MAX_KEYFRAMES", limits::MAX_KEYFRAMES as u64),
        ("MAX_KEYFRAME_STOPS", limits::MAX_KEYFRAME_STOPS as u64),
        ("MAX_GRADIENT_STOPS", limits::MAX_GRADIENT_STOPS as u64),
        ("MAX_WIDGETS", limits::MAX_WIDGETS as u64),
    ];
    let guide = read_doc(GUIDE);
    let mut seen = BTreeSet::new();
    for line in guide.lines().filter(|line| line.starts_with('|')) {
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        let Some(name) = cells
            .get(1)
            .and_then(|c| c.strip_prefix("`limits::"))
            .and_then(|c| c.strip_suffix('`'))
        else {
            continue;
        };
        let (_, value) = table
            .iter()
            .find(|(constant, _)| *constant == name)
            .unwrap_or_else(|| panic!("`limits::{name}` is not in the test table"));
        let documented: u64 = cells[2]
            .replace([',', '_'], "")
            .parse()
            .unwrap_or_else(|_| {
                panic!(
                    "`limits::{name}`: value cell `{}` is not a number",
                    cells[2]
                )
            });
        assert_eq!(documented, *value, "limits::{name} differs from the engine");
        seen.insert(name.to_owned());
    }
    assert_eq!(
        seen.len(),
        table.len(),
        "the guide must document every limit of the test table; documented: {seen:?}"
    );
}

/// Backticked repository paths must exist, so a renamed file cannot leave a stale claim.
#[test]
fn repository_paths_named_in_the_pages_exist() {
    let prefixes = [
        "crates/",
        "apps/",
        "docs/",
        "examples/",
        "tests/",
        "fuzz/",
        "scripts/",
        "sdk/",
    ];
    for doc in [GUIDE, CHECKLIST] {
        let text = read_doc(doc);
        let mut in_fence = false;
        for line in text.lines() {
            if line.starts_with("```") {
                in_fence = !in_fence;
                continue;
            }
            if in_fence {
                continue;
            }
            for (index, piece) in line.split('`').enumerate() {
                if index % 2 == 0 || !prefixes.iter().any(|p| piece.starts_with(p)) {
                    continue;
                }
                if piece.contains(' ') || piece.contains('<') || piece.contains('*') {
                    continue;
                }
                // Names inside a scene project, not in this repository.
                if matches!(
                    piece,
                    "tests/scene.tests.json"
                        | "tests/goldens"
                        | "tests/goldens/"
                        | "sdk/tsconfig.base.json"
                ) {
                    continue;
                }
                let path = piece.trim_end_matches('/');
                // `path::item` and `path#anchor` forms name the file before the separator.
                let path = path.split(['#', ':']).next().unwrap_or(path);
                assert!(
                    root().join(path).exists(),
                    "{doc} names `{piece}`, which does not exist"
                );
            }
        }
    }
}

#[test]
fn the_pages_are_linked_from_the_readme_and_the_documentation_index() {
    for (file, needle) in [
        ("README.md", "docs/engine/authoring-guide.md"),
        (
            "README.md",
            "docs/security/scene-program-review-checklist.md",
        ),
        ("docs/documentation-index.md", "engine/authoring-guide.md"),
        (
            "docs/documentation-index.md",
            "security/scene-program-review-checklist.md",
        ),
    ] {
        assert!(read_doc(file).contains(needle), "{file} must link {needle}");
    }
}
