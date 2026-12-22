//! `asciiwall init` and `asciiwall build`: TypeScript + CSS scene projects (SDK-009).
//!
//! A project is a directory with an `asciiwall.scene.json` project file (data only: id, title,
//! entry module, stylesheet, output directory and golden-test file, all project-relative), the
//! sources under `src/`, the embedded `@asciiwall/sdk` types under `sdk/` and golden cases under
//! `tests/`.
//!
//! - `init` writes the template from data embedded in the CLI. It never overwrites anything: the
//!   directory must be new or empty and every file is created exclusively.
//! - `package pack <project>` (SDK-010, `author_pack.rs`) builds like `build` and packs the
//!   compiled `scene.json` with the project's `package/` directory, never its sources.
//! - `build` reads the sources as bounded bytes (an oversized file is reported by size with its
//!   front end's diagnostic and never read whole), compiles them with
//!   `ascii_author::build_validated` (which re-checks its own output with the engine's decoder,
//!   verifier and budget preflight, then with the package validator, node schemas included),
//!   and writes `scene.map.json` and then `scene.json`, each through the CLI's atomic
//!   publication: a failed build writes nothing, so a previous good `scene.json` is never
//!   replaced. `--check` writes nothing and compares the outputs byte for byte (exit 3 on drift).
//!
//! Nothing here opens a socket, reads the network or starts a process; source text is only ever
//! data for the compiler (SEC-006, SEC-007).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ascii_author::codegen::BuildOutput;
use ascii_author::{
    BuildDiagnostic, BuildInput, Code, Diagnostic, Severity, SourceFile, SourceKind, Span, TsLimits,
};
use ascii_core::CancellationToken;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::author_template as template;
use crate::diagnostic::{CliError, strip_terminal_controls};
use crate::package::Report;

/// The project file name.
pub(crate) const PROJECT_FILE: &str = "asciiwall.scene.json";
/// Largest project file accepted.
const MAX_PROJECT_BYTES: u64 = 64 * 1024;
/// Largest stylesheet the CSS front end accepts (`SDK-CSS001` beyond it).
pub(crate) const MAX_STYLESHEET_BYTES: usize = ascii_author::css::tokenizer::MAX_SOURCE_BYTES;
/// Longest project-relative path accepted in the project file.
const MAX_PROJECT_PATH_BYTES: usize = 240;
/// Human failure output keeps whole diagnostics up to about this many characters.
const HUMAN_MESSAGE_BUDGET: usize = 3_600;
/// How often the bridge thread forwards a Ctrl+C cancellation to the compiler.
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// A loaded, validated project file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Project {
    /// The project directory as given.
    pub root: PathBuf,
    pub id: String,
    pub title: String,
    /// Project-relative entry module (for example `src/scene.ts`).
    pub entry: String,
    /// Project-relative stylesheet, if any.
    pub stylesheet: Option<String>,
    /// Project-relative output directory.
    pub out: String,
    /// Project-relative golden test file.
    pub tests: String,
    /// Project-relative package directory (`manifest.source.json`, previews, fallback and
    /// licences) that `package pack <project>` combines with the compiled `scene.json`.
    pub package: String,
}

impl Project {
    pub(crate) fn path(&self, relative: &str) -> PathBuf {
        let mut path = self.root.clone();
        for part in relative.split('/') {
            path.push(part);
        }
        path
    }

    pub(crate) fn entry_path(&self) -> PathBuf {
        self.path(&self.entry)
    }

    pub(crate) fn stylesheet_path(&self) -> Option<PathBuf> {
        self.stylesheet.as_deref().map(|path| self.path(path))
    }
}

fn invalid_project(message: impl Into<String>) -> CliError {
    CliError::dynamic(3, "project.invalid", "validation", message.into())
}

/// A project-relative path: forward slashes, normal components only, bounded length.
fn relative_path(key: &str, value: &Value) -> Result<String, CliError> {
    let Some(text) = value.as_str() else {
        return Err(invalid_project(format!(
            "{PROJECT_FILE}: `{key}` must be a string"
        )));
    };
    let valid = !text.is_empty()
        && text.len() <= MAX_PROJECT_PATH_BYTES
        && !text.contains(['\\', ':', '\0'])
        && !text.starts_with('/')
        && text.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && part.chars().all(|c| !c.is_control())
        });
    if !valid {
        return Err(invalid_project(format!(
            "{PROJECT_FILE}: `{key}` must be a relative path inside the project using `/` (no `..`, drive or absolute paths)"
        )));
    }
    Ok(text.to_owned())
}

/// Reads and validates `<dir>/asciiwall.scene.json`.
pub(crate) fn load_project(dir: &Path) -> Result<Project, CliError> {
    let path = dir.join(PROJECT_FILE);
    let metadata = fs::metadata(&path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            CliError::dynamic(
                3,
                "project.missing",
                "validation",
                format!(
                    "{} has no {PROJECT_FILE}; create a project with `asciiwall init <dir>`",
                    display(dir)
                ),
            )
        } else {
            io_error("cannot read the project file", &error)
        }
    })?;
    if !metadata.is_file() {
        return Err(invalid_project(format!(
            "{PROJECT_FILE} is not a regular file"
        )));
    }
    if metadata.len() > MAX_PROJECT_BYTES {
        return Err(CliError::resource("the project file exceeds 64 KiB"));
    }
    let bytes = read_bounded(&path, MAX_PROJECT_BYTES)
        .map_err(|error| io_error("cannot read the project file", &error))?
        .ok_or_else(|| CliError::resource("the project file exceeds 64 KiB"))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| invalid_project(format!("{PROJECT_FILE} is not valid JSON: {error}")))?;
    parse_project(dir, &value)
}

fn parse_project(dir: &Path, value: &Value) -> Result<Project, CliError> {
    let Some(object) = value.as_object() else {
        return Err(invalid_project(format!(
            "{PROJECT_FILE} must be a JSON object"
        )));
    };
    const KEYS: [&str; 9] = [
        "schema",
        "id",
        "title",
        "entry",
        "stylesheet",
        "out",
        "tests",
        "package",
        "$comment",
    ];
    if let Some(unknown) = object.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(invalid_project(format!(
            "{PROJECT_FILE}: unknown key `{}`",
            strip_terminal_controls(unknown)
        )));
    }
    if object.get("schema") != Some(&json!(1)) {
        return Err(invalid_project(format!(
            "{PROJECT_FILE}: `schema` must be 1"
        )));
    }
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| ascii_program::Ident::new(id).is_some())
        .ok_or_else(|| {
            invalid_project(format!(
                "{PROJECT_FILE}: `id` must be a lowercase identifier (a-z, 0-9, -)"
            ))
        })?
        .to_owned();
    let title = match object.get("title") {
        None => id.clone(),
        Some(Value::String(title))
            if !title.is_empty()
                && title.chars().count() <= 120
                && !title.chars().any(char::is_control) =>
        {
            title.clone()
        }
        Some(_) => {
            return Err(invalid_project(format!(
                "{PROJECT_FILE}: `title` must be 1 to 120 characters without controls"
            )));
        }
    };
    let entry = relative_path(
        "entry",
        object.get("entry").unwrap_or(&json!("src/scene.ts")),
    )?;
    let stylesheet = match object.get("stylesheet") {
        None => Some("src/style.css".to_owned()),
        Some(Value::Null) => None,
        Some(value) => Some(relative_path("stylesheet", value)?),
    };
    let out = relative_path("out", object.get("out").unwrap_or(&json!("out")))?;
    let tests = relative_path(
        "tests",
        object
            .get("tests")
            .unwrap_or(&json!("tests/scene.tests.json")),
    )?;
    let package = relative_path(
        "package",
        object.get("package").unwrap_or(&json!("package")),
    )?;
    Ok(Project {
        root: dir.to_path_buf(),
        id,
        title,
        entry,
        stylesheet,
        out,
        tests,
        package,
    })
}

/// Reads at most `limit` bytes; `None` when the file is larger.
pub(crate) fn read_bounded(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

pub(crate) fn io_error(context: &'static str, error: &io::Error) -> CliError {
    match error.kind() {
        io::ErrorKind::PermissionDenied => {
            CliError::dynamic(5, "cli.permission-denied", "permission", context)
        }
        _ => CliError::dynamic(8, "cli.io", "io", context),
    }
}

/// A path as the author typed it, without terminal controls.
pub(crate) fn display(path: &Path) -> String {
    let name = strip_terminal_controls(&path.to_string_lossy());
    name.chars().take(260).collect()
}

// ---------------------------------------------------------------------------------------------
// Sources and compilation
// ---------------------------------------------------------------------------------------------

/// One source as read: its bytes, or its length when it is over the front end's limit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SourceBytes {
    Text(Vec<u8>),
    TooLarge(u64),
}

/// The sources of one build, read as bounded bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Sources {
    pub script: SourceBytes,
    pub stylesheet: Option<SourceBytes>,
}

fn read_source(path: &Path, limit: usize, what: &'static str) -> Result<SourceBytes, CliError> {
    let metadata = fs::metadata(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            CliError::dynamic(
                8,
                "build.source-missing",
                "io",
                format!("the {what} {} does not exist", display(path)),
            )
        } else {
            io_error("cannot read a scene source", &error)
        }
    })?;
    if !metadata.is_file() {
        return Err(CliError::dynamic(
            3,
            "cli.validation",
            "validation",
            format!("the {what} {} is not a regular file", display(path)),
        ));
    }
    if metadata.len() > limit as u64 {
        return Ok(SourceBytes::TooLarge(metadata.len()));
    }
    match read_bounded(path, limit as u64)
        .map_err(|error| io_error("cannot read a scene source", &error))?
    {
        Some(bytes) => Ok(SourceBytes::Text(bytes)),
        None => Ok(SourceBytes::TooLarge(metadata.len().max(limit as u64 + 1))),
    }
}

/// Reads the entry module and stylesheet of `project`.
pub(crate) fn read_sources(project: &Project) -> Result<Sources, CliError> {
    let script = read_source(
        &project.entry_path(),
        TsLimits::DEFAULT.max_source_bytes,
        "entry module",
    )?;
    let stylesheet = project
        .stylesheet_path()
        .map(|path| read_source(&path, MAX_STYLESHEET_BYTES, "stylesheet"))
        .transpose()?;
    Ok(Sources { script, stylesheet })
}

/// The result of compiling a project: the compiler output and the inputs its spans refer to.
pub(crate) struct Compiled {
    pub script_name: String,
    pub stylesheet_name: String,
    pub script: Vec<u8>,
    pub stylesheet: Option<Vec<u8>>,
    pub output: BuildOutput,
}

impl Compiled {
    pub(crate) fn input(&self) -> BuildInput<'_> {
        BuildInput {
            script: &self.script,
            script_name: &self.script_name,
            stylesheet: self.stylesheet.as_deref(),
            stylesheet_name: &self.stylesheet_name,
        }
    }

    pub(crate) fn errors(&self) -> usize {
        self.count(Severity::Error)
    }

    pub(crate) fn warnings(&self) -> usize {
        self.count(Severity::Warning)
    }

    fn count(&self, severity: Severity) -> usize {
        self.output
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.diagnostic.severity == severity)
            .count()
    }

    /// Every diagnostic as JSON with `file`, `line`, `column` and `code`.
    pub(crate) fn diagnostics_json(&self) -> Vec<Value> {
        let script = valid_prefix(&self.script);
        let stylesheet = valid_prefix(self.stylesheet.as_deref().unwrap_or_default());
        let script_file = SourceFile::new(&self.script_name, script);
        let style_file = SourceFile::new(&self.stylesheet_name, stylesheet);
        self.output
            .diagnostics
            .iter()
            .map(|diagnostic| match diagnostic.source {
                SourceKind::Script => diagnostic.diagnostic.to_json(&script_file),
                SourceKind::Stylesheet => diagnostic.diagnostic.to_json(&style_file),
            })
            .collect()
    }

    /// Diagnostics rendered as `error[CODE]: message` blocks with source excerpts, capped at
    /// whole diagnostics around [`HUMAN_MESSAGE_BUDGET`] characters.
    pub(crate) fn render_human(&self, cap: bool) -> String {
        let script = String::from_utf8_lossy(&self.script);
        let stylesheet = self
            .stylesheet
            .as_deref()
            .map(String::from_utf8_lossy)
            .unwrap_or_default();
        let script_file = SourceFile::new(&self.script_name, &script);
        let style_file = SourceFile::new(&self.stylesheet_name, &stylesheet);
        let mut text = String::new();
        let mut shown = 0usize;
        for diagnostic in &self.output.diagnostics {
            let file = match diagnostic.source {
                SourceKind::Script => &script_file,
                SourceKind::Stylesheet => &style_file,
            };
            let rendered = diagnostic.diagnostic.render(file);
            if cap && shown > 0 && text.len() + rendered.len() > HUMAN_MESSAGE_BUDGET {
                break;
            }
            text.push_str(&rendered);
            text.push('\n');
            shown += 1;
        }
        let hidden = self.output.diagnostics.len() - shown;
        if hidden > 0 {
            text.push_str(&format!(
                "... {} not shown; use --json for every diagnostic\n",
                plural(hidden, "more diagnostic")
            ));
        }
        text
    }
}

/// Text for line/column mapping (invalid UTF-8 is reported at its first bad byte).
fn valid_prefix(bytes: &[u8]) -> &str {
    match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default(),
    }
}

pub(crate) fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        format!("1 {word}")
    } else {
        format!("{count} {word}s")
    }
}

/// Compiles `sources` as `project`'s files; oversized sources become their size diagnostics.
/// `None` when cancellation won.
pub(crate) fn compile(
    project: &Project,
    sources: Sources,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<Compiled> {
    let script_name = project.entry.clone();
    let stylesheet_name = project
        .stylesheet
        .clone()
        .unwrap_or_else(|| "style.css".to_owned());
    let mut early = Vec::new();
    let script = match sources.script {
        SourceBytes::Text(bytes) => bytes,
        SourceBytes::TooLarge(len) => {
            early.push(BuildDiagnostic {
                source: SourceKind::Script,
                diagnostic: ascii_author::source_too_large(len, &TsLimits::DEFAULT),
            });
            Vec::new()
        }
    };
    let stylesheet = match sources.stylesheet {
        None => None,
        Some(SourceBytes::Text(bytes)) => Some(bytes),
        Some(SourceBytes::TooLarge(len)) => {
            early.push(BuildDiagnostic {
                source: SourceKind::Stylesheet,
                diagnostic: Diagnostic::error(
                    Code::Css001,
                    Span::at(0),
                    format!(
                        "stylesheet is {len} bytes; the limit is {MAX_STYLESHEET_BYTES} bytes (256 KiB)"
                    ),
                )
                .with_label("stylesheet too large")
                .with_help("split the stylesheet or remove unused rules"),
            });
            Some(Vec::new())
        }
    };
    let mut compiled = Compiled {
        script_name,
        stylesheet_name,
        script,
        stylesheet,
        output: BuildOutput::default(),
    };
    if !early.is_empty() {
        compiled.output.diagnostics = early;
        return Some(compiled);
    }
    if cancelled() {
        return None;
    }
    let cancel = AtomicBool::new(false);
    let done = AtomicBool::new(false);
    let output = std::thread::scope(|scope| {
        let bridge = scope.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if cancelled() {
                    cancel.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::park_timeout(CANCEL_POLL);
            }
        });
        let output = ascii_author::build_validated(
            &compiled.input(),
            &TsLimits::DEFAULT,
            &cancel,
            &engine_validation,
        );
        done.store(true, Ordering::Release);
        bridge.thread().unpark();
        output
    });
    if output.cancelled {
        return None;
    }
    compiled.output = output;
    Some(compiled)
}

/// The package validator's full check of a compiled scene, as import will run it (node
/// schemas included, which the compiler's own self-check cannot see for `builtin` layers).
fn engine_validation(scene_json: &[u8]) -> Result<(), ascii_author::EngineRejection> {
    ascii_package::validate_scene_document(scene_json)
        .map(drop)
        .map_err(|error| ascii_author::EngineRejection {
            location: error.location,
            message: error.message,
        })
}

/// The failure of a build with errors: exit 3 with every diagnostic under `result`.
pub(crate) fn build_failed(compiled: &Compiled, project: &Project) -> CliError {
    let errors = compiled.errors().max(1);
    let mut message = compiled.render_human(true);
    message.push_str(&format!(
        "{}: the build failed ({}); nothing was written",
        project.id,
        plural(errors, "error")
    ));
    let mut error = CliError::dynamic(3, "build.failed", "validation", message);
    error.result = Some(json!({
        "project": project.id,
        "errors": errors,
        "warnings": compiled.warnings(),
        "diagnostics": compiled.diagnostics_json(),
    }));
    error
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// init
// ---------------------------------------------------------------------------------------------

/// A scene id derived from a directory name: lowercase letters, digits and `-`.
fn derive_id(dir: &Path) -> String {
    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut id = String::new();
    for c in name.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            id.push(c);
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
        if id.len() >= 48 {
            break;
        }
    }
    let id = id.trim_end_matches('-').to_owned();
    if ascii_program::Ident::new(&id).is_some() {
        id
    } else {
        "my-scene".to_owned()
    }
}

fn create_new(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

/// `asciiwall init <dir> [--id ID]`.
pub fn init(dir: &Path, id: Option<&str>) -> Result<Report, CliError> {
    if dir.as_os_str().is_empty() {
        return Err(CliError::usage("the project directory must not be empty"));
    }
    match fs::symlink_metadata(dir) {
        Ok(metadata) if !metadata.is_dir() => {
            return Err(CliError::dynamic(
                12,
                "init.not-empty",
                "conflict",
                format!("{} exists and is not a directory", display(dir)),
            ));
        }
        Ok(_) => {
            let mut entries = fs::read_dir(dir)
                .map_err(|error| io_error("cannot read the project directory", &error))?;
            if entries.next().is_some() {
                return Err(CliError::dynamic(
                    12,
                    "init.not-empty",
                    "conflict",
                    format!(
                        "{} is not empty; init only writes into a new or empty directory",
                        display(dir)
                    ),
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error("cannot read the project directory", &error)),
    }
    let id = match id {
        Some(id) if ascii_program::Ident::new(id).is_some() => id.to_owned(),
        Some(_) => {
            return Err(CliError::usage(
                "--id must be a lowercase identifier (a-z, 0-9, -, starting with a letter)",
            ));
        }
        None => derive_id(&std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf())),
    };
    let sdk = ascii_author::sdk_types::files().map_err(|error| {
        CliError::dynamic(
            15,
            "init.internal",
            "internal",
            format!("cannot render the SDK types: {error}"),
        )
    })?;
    let mut project = Map::new();
    project.insert("schema".to_owned(), json!(1));
    project.insert("id".to_owned(), json!(id));
    project.insert("title".to_owned(), json!(id));
    project.insert("entry".to_owned(), json!("src/scene.ts"));
    project.insert("stylesheet".to_owned(), json!("src/style.css"));
    project.insert("out".to_owned(), json!("out"));
    project.insert("tests".to_owned(), json!("tests/scene.tests.json"));
    let mut project_json = serde_json::to_string_pretty(&Value::Object(project))
        .map_err(|_| CliError::dynamic(15, "init.internal", "internal", "cannot render JSON"))?;
    project_json.push('\n');
    let mut files: Vec<(String, Vec<u8>)> = vec![
        (PROJECT_FILE.to_owned(), project_json.into_bytes()),
        (
            "src/scene.ts".to_owned(),
            template::SCENE_TS.replace("{{ID}}", &id).into_bytes(),
        ),
        ("src/style.css".to_owned(), template::STYLE_CSS.into()),
        ("tsconfig.json".to_owned(), template::TSCONFIG.into()),
        (
            "tests/scene.tests.json".to_owned(),
            template::SCENE_TESTS.into(),
        ),
        (".gitignore".to_owned(), template::GITIGNORE.into()),
        (
            "README.md".to_owned(),
            template::README.replace("{{ID}}", &id).into_bytes(),
        ),
    ];
    files.extend(sdk.iter().map(|file| {
        (
            format!("sdk/{}", file.name),
            file.contents.as_bytes().to_vec(),
        )
    }));
    for sub in ["", "src", "tests", "sdk"] {
        fs::create_dir_all(dir.join(sub))
            .map_err(|error| io_error("cannot create the project directory", &error))?;
    }
    for (name, contents) in &files {
        let mut path = dir.to_path_buf();
        for part in name.split('/') {
            path.push(part);
        }
        create_new(&path, contents).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                CliError::dynamic(
                    12,
                    "init.not-empty",
                    "conflict",
                    format!("{name} appeared while the project was being written"),
                )
            } else {
                io_error("cannot write the project files", &error)
            }
        })?;
    }
    let shown = display(dir);
    let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    Ok(Report {
        command: "init",
        human: format!(
            "created scene project `{id}` in {shown} ({})\nnext: asciiwall build {shown}\n",
            plural(files.len(), "file")
        ),
        json: json!({
            "dir": shown,
            "id": id,
            "files": names,
            "sdk_version": ascii_author::sdk_types::PACKAGE_VERSION,
        }),
    })
}

// ---------------------------------------------------------------------------------------------
// build
// ---------------------------------------------------------------------------------------------

/// The written outputs of a build.
const SCENE_FILE: &str = "scene.json";
const SOURCE_MAP_FILE: &str = "scene.map.json";

fn budget_json(build: &ascii_author::Build) -> Value {
    json!({
        "programs": build.report.programs.iter().map(|program| json!({
            "id": program.id.as_str(),
            "role": program.role.key(),
            "static_cost": program.static_cost,
            "limit": program.limit,
            "ops": program.ops,
            "registers": program.registers,
        })).collect::<Vec<_>>(),
        "reference_cells": build.report.reference_cells,
        "reference_fits": build.report.reference.is_ok(),
    })
}

/// `asciiwall build [<dir>] [--out DIR] [--check]`.
pub fn build(
    dir: &Path,
    out: Option<&Path>,
    check: bool,
    reproduce: Option<&Path>,
    token: &CancellationToken,
) -> Result<Report, CliError> {
    let project = load_project(dir)?;
    let sources = read_sources(&project)?;
    let compiled = compile(&project, sources, &|| token.is_cancelled())
        .ok_or_else(|| CliError::cancelled("the build was cancelled; nothing was written"))?;
    if token.is_cancelled() {
        return Err(CliError::cancelled(
            "the build was cancelled; nothing was written",
        ));
    }
    let Some(build) = compiled
        .output
        .build
        .as_ref()
        .filter(|_| !compiled.output.has_errors())
    else {
        return Err(build_failed(&compiled, &project));
    };
    if let Some(archive) = reproduce {
        return crate::author_pack::reproduce(&project, &compiled, archive, token);
    }
    let out_dir = out.map_or_else(|| project.path(&project.out), Path::to_path_buf);
    let shown = display(&out_dir);
    let outputs = [
        (SOURCE_MAP_FILE, build.source_map_json.as_bytes()),
        (SCENE_FILE, build.scene_json.as_bytes()),
    ];
    let files = json!({
        "scene": {
            "path": format!("{shown}/{SCENE_FILE}"),
            "bytes": build.scene_json.len(),
            "sha256": sha256_hex(build.scene_json.as_bytes()),
        },
        "source_map": {
            "path": format!("{shown}/{SOURCE_MAP_FILE}"),
            "bytes": build.source_map_json.len(),
        },
    });
    let mut result = json!({
        "project": project.id,
        "out": shown,
        "files": files,
        "written": false,
        "checked": check,
        "features": build.features,
        "capabilities": build.capabilities,
        "presets": build.presets.iter().map(|preset| preset.id.as_str()).collect::<Vec<_>>(),
        "budget": budget_json(build),
        "warnings": compiled.warnings(),
        "diagnostics": compiled.diagnostics_json(),
    });
    let mut human = compiled.render_human(false);
    if check {
        let mut stale = Vec::new();
        for (name, bytes) in outputs {
            match fs::read(out_dir.join(name)) {
                Ok(existing) if existing == bytes => {}
                Ok(_) => stale.push(format!("{name} differs")),
                Err(_) => stale.push(format!("{name} is missing")),
            }
        }
        if !stale.is_empty() {
            let mut error = CliError::dynamic(
                3,
                "build.check-mismatch",
                "validation",
                format!(
                    "{shown} does not match a fresh build of `{}`: {}; run `asciiwall build` and commit the output",
                    project.id,
                    stale.join(", ")
                ),
            );
            result["stale"] = json!(stale);
            error.result = Some(result);
            return Err(error);
        }
        human.push_str(&format!(
            "{shown} matches a fresh build of `{}` (scene.json sha256 {})\n",
            project.id,
            sha256_hex(build.scene_json.as_bytes())
        ));
        return Ok(Report {
            command: "build",
            human,
            json: result,
        });
    }
    fs::create_dir_all(&out_dir)
        .map_err(|error| io_error("cannot create the output directory", &error))?;
    for (name, bytes) in outputs {
        crate::output::publish_file(&out_dir.join(name), true, token, |file| {
            file.write_all(bytes)
        })
        .map_err(|error| match error {
            crate::output::PublishError::Cancelled => {
                CliError::cancelled("the build was cancelled; scene.json was not replaced")
            }
            crate::output::PublishError::Io(error) => {
                io_error("cannot write the build output", &error)
            }
            _ => CliError::io("cannot write the build output"),
        })?;
    }
    result["written"] = json!(true);
    human.push_str(&format!(
        "built `{}` into {shown}/{SCENE_FILE} ({} bytes, {}, features: {})\n",
        project.id,
        build.scene_json.len(),
        plural(build.report.programs.len(), "program"),
        if build.features.is_empty() {
            "none".to_owned()
        } else {
            build.features.join(", ")
        }
    ));
    Ok(Report {
        command: "build",
        human,
        json: result,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_paths_must_stay_inside_the_project() {
        for bad in [
            "../x.ts", "/abs.ts", "C:/x.ts", "a\\b.ts", "a//b.ts", "./a.ts", "a/./b", "",
        ] {
            assert!(relative_path("entry", &json!(bad)).is_err(), "{bad}");
        }
        assert_eq!(
            relative_path("entry", &json!("src/scène 1.ts")).unwrap(),
            "src/scène 1.ts"
        );
    }

    #[test]
    fn ids_are_derived_from_directory_names() {
        assert_eq!(derive_id(Path::new("/x/My Cool_Scene!")), "my-cool-scene");
        assert_eq!(derive_id(Path::new("/x/123")), "my-scene");
        assert_eq!(derive_id(Path::new("/x/étoile")), "toile");
    }

    #[test]
    fn project_file_rejects_unknown_keys_and_bad_ids() {
        let dir = Path::new(".");
        assert!(parse_project(dir, &json!({"schema": 1, "id": "a", "run": "x"})).is_err());
        assert!(parse_project(dir, &json!({"schema": 1, "id": "A"})).is_err());
        assert!(parse_project(dir, &json!({"schema": 2, "id": "a"})).is_err());
        let project =
            parse_project(dir, &json!({"schema": 1, "id": "a", "stylesheet": null})).unwrap();
        assert_eq!(project.entry, "src/scene.ts");
        assert_eq!(project.stylesheet, None);
        assert_eq!(project.out, "out");
        assert_eq!(project.package, "package");
        assert!(parse_project(dir, &json!({"schema": 1, "id": "a", "package": "../p"})).is_err());
    }
}
