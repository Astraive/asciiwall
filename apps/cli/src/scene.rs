//! `asciiwall scene check`: run the TypeScript authoring front end (SDK-006) on one entry module.
//!
//! The source is read as bytes from a regular local file, bounded by the front end's size limit,
//! and handed to `ascii_author`, which parses it with oxc on its own large-stack worker thread,
//! enforces the deterministic authoring subset and lowers it to a typed HIR. Nothing executes
//! the source and nothing is written: the command only reports coded diagnostics (SDK-TS0xx,
//! SDK-TY0xx) with their spans, or a summary of the checked scene. Code generation and
//! `asciiwall build` belong to later tickets (SDK-007, SDK-009).
//!
//! `asciiwall scene sdk-types` writes the `@asciiwall/sdk` type package that this build of the
//! compiler generates from its surface registry (SDK-008), so a project can get editor types
//! offline; `--check` compares a directory with it instead.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ascii_author::ts::hir::{HirLayer, HirLayerKind, HirModule};
use ascii_author::{Diagnostic, Severity, SourceFile, TsLimits, TsOutput};
use ascii_core::CancellationToken;
use serde_json::{Value, json};

use crate::diagnostic::{CliError, strip_terminal_controls};
use crate::package::Report;

/// Human failure output keeps whole diagnostics up to about this many characters; the shared
/// error printer truncates longer messages, and `--json` always carries every diagnostic.
const HUMAN_MESSAGE_BUDGET: usize = 3_600;

/// How often the bridge thread forwards a Ctrl+C cancellation to the front end.
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// Checks one TypeScript scene module.
pub fn check(source: &Path, token: &CancellationToken) -> Result<Report, CliError> {
    check_with(source, &TsLimits::DEFAULT, token)
}

fn check_with(
    source: &Path,
    limits: &TsLimits,
    token: &CancellationToken,
) -> Result<Report, CliError> {
    let name = display_name(source);
    let (bytes, output) = match read_source(source, limits)? {
        Source::Text(bytes) => run_front_end(&bytes, limits, token)
            .map(|output| (bytes, output))
            .ok_or_else(cancelled)?,
        Source::TooLarge(len) => (
            Vec::new(),
            TsOutput {
                module: None,
                diagnostics: vec![ascii_author::source_too_large(len, limits)],
                cancelled: false,
            },
        ),
    };
    if output.cancelled || token.is_cancelled() {
        return Err(cancelled());
    }
    let file = SourceFile::new(&name, valid_prefix(&bytes));
    let diagnostics: Vec<Value> = output
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.to_json(&file))
        .collect();
    let errors = count(&output.diagnostics, Severity::Error);
    let warnings = count(&output.diagnostics, Severity::Warning);
    match output.module {
        Some(module) if errors == 0 => Ok(Report {
            command: "scene.check",
            human: success_text(&name, &module, &output.diagnostics, &file),
            json: json!({
                "source": name,
                "subset": "ok",
                "errors": 0,
                "warnings": warnings,
                "scene": scene_summary(&module),
                "diagnostics": diagnostics,
            }),
        }),
        _ => {
            let mut error = CliError::dynamic(
                3,
                "scene.check-failed",
                "validation",
                failure_text(&name, errors, &output.diagnostics, &file),
            );
            error.result = Some(json!({
                "source": name,
                "subset": "rejected",
                "errors": errors,
                "warnings": warnings,
                "diagnostics": diagnostics,
            }));
            Err(error)
        }
    }
}

enum Source {
    Text(Vec<u8>),
    /// The file is over the size limit; its length in bytes.
    TooLarge(u64),
}

/// Reads at most `max_source_bytes + 1` bytes, so an oversized or growing file is rejected by
/// size without being read whole.
fn read_source(path: &Path, limits: &TsLimits) -> Result<Source, CliError> {
    let metadata =
        fs::metadata(path).map_err(|error| io_error("cannot read scene source", &error))?;
    if !metadata.is_file() {
        return Err(CliError::validation("scene source must be a regular file"));
    }
    let limit = limits.max_source_bytes as u64;
    if metadata.len() > limit {
        return Ok(Source::TooLarge(metadata.len()));
    }
    let file = File::open(path).map_err(|error| io_error("cannot open scene source", &error))?;
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io_error("cannot read scene source", &error))?;
    if bytes.len() as u64 > limit {
        return Ok(Source::TooLarge(metadata.len().max(bytes.len() as u64)));
    }
    Ok(Source::Text(bytes))
}

/// Runs the front end while a bridge thread forwards Ctrl+C from the CLI's cancellation token
/// to the front end's flag. Returns `None` when cancellation won.
fn run_front_end(bytes: &[u8], limits: &TsLimits, token: &CancellationToken) -> Option<TsOutput> {
    if token.is_cancelled() {
        return None;
    }
    let cancel = AtomicBool::new(false);
    let done = AtomicBool::new(false);
    let output = std::thread::scope(|scope| {
        let bridge = scope.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if token.is_cancelled() {
                    cancel.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::park_timeout(CANCEL_POLL);
            }
        });
        let output = ascii_author::check_module_with(bytes, limits, &cancel);
        done.store(true, Ordering::Release);
        bridge.thread().unpark();
        output
    });
    (!output.cancelled).then_some(output)
}

fn cancelled() -> CliError {
    CliError::cancelled("scene check cancelled")
}

fn io_error(context: &'static str, error: &io::Error) -> CliError {
    if error.kind() == io::ErrorKind::PermissionDenied {
        CliError::dynamic(5, "cli.permission-denied", "permission", context)
    } else {
        CliError::dynamic(8, "cli.io", "io", context)
    }
}

/// The path as the author typed it, without terminal controls, for `file:line:column` output.
fn display_name(path: &Path) -> String {
    let name = strip_terminal_controls(&path.to_string_lossy());
    name.chars().take(260).collect()
}

/// Text for line/column mapping. Invalid UTF-8 is reported by the front end at its first bad
/// byte, so the valid prefix is enough to place it.
fn valid_prefix(bytes: &[u8]) -> &str {
    match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default(),
    }
}

fn count(diagnostics: &[Diagnostic], severity: Severity) -> usize {
    diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == severity)
        .count()
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        format!("1 {word}")
    } else {
        format!("{count} {word}s")
    }
}

fn success_text(
    name: &str,
    module: &HirModule,
    diagnostics: &[Diagnostic],
    file: &SourceFile<'_>,
) -> String {
    let scene = &module.scene;
    let mut text = String::new();
    for diagnostic in diagnostics {
        text.push_str(&diagnostic.render(file));
        text.push('\n');
    }
    text.push_str(&format!(
        "{name}: scene `{}` passes the TypeScript authoring subset ({}, {}, {}, {})\n",
        scene.id,
        plural(scene.params.len(), "parameter"),
        plural(scene.presets.len(), "preset"),
        plural(count_layers(&scene.layers), "layer"),
        plural(module.programs.len(), "program"),
    ));
    for program in &module.programs {
        text.push_str(&format!(
            "  {} {}: loop nesting {}, trip product {}, {} HIR nodes\n",
            program.layer,
            program.role.key(),
            program.loop_nesting,
            program.trip_product,
            program.node_count,
        ));
    }
    text
}

fn failure_text(
    name: &str,
    errors: usize,
    diagnostics: &[Diagnostic],
    file: &SourceFile<'_>,
) -> String {
    let mut text = String::new();
    let mut shown = 0usize;
    for diagnostic in diagnostics {
        let rendered = diagnostic.render(file);
        if shown > 0 && text.len() + rendered.len() > HUMAN_MESSAGE_BUDGET {
            break;
        }
        text.push_str(&rendered);
        text.push('\n');
        shown += 1;
    }
    let hidden = diagnostics.len() - shown;
    if hidden > 0 {
        text.push_str(&format!(
            "... {} not shown; use --json for every diagnostic\n",
            plural(hidden, "more diagnostic")
        ));
    }
    text.push_str(&format!(
        "{name}: rejected by the TypeScript authoring subset ({})",
        plural(errors.max(1), "error")
    ));
    text
}

fn count_layers(layers: &[HirLayer]) -> usize {
    layers
        .iter()
        .map(|layer| match &layer.kind {
            HirLayerKind::Group { layers } => 1 + count_layers(layers),
            _ => 1,
        })
        .sum()
}

fn layer_summary(layer: &HirLayer) -> Value {
    let kind = match &layer.kind {
        HirLayerKind::Field { .. } => "field",
        HirLayerKind::Particles(_) => "particles",
        HirLayerKind::Overlay { .. } => "overlay",
        HirLayerKind::Builtin { .. } => "builtin",
        HirLayerKind::Group { .. } => "group",
    };
    let mut value = json!({ "id": layer.id.as_str(), "kind": kind });
    match &layer.kind {
        HirLayerKind::Particles(particles) => {
            value["capacity"] = json!(particles.capacity);
        }
        HirLayerKind::Overlay { widgets } => {
            value["widgets"] = json!(widgets.len());
        }
        HirLayerKind::Builtin { kind, .. } => {
            value["builtin"] = json!(kind.as_str());
        }
        HirLayerKind::Group { layers } => {
            value["layers"] = layers.iter().map(layer_summary).collect();
        }
        HirLayerKind::Field { .. } => {}
    }
    value
}

fn scene_summary(module: &HirModule) -> Value {
    let scene = &module.scene;
    json!({
        "id": scene.id.as_str(),
        "seed": scene.seed,
        "parameters": scene
            .params
            .iter()
            .map(|param| param.decl.id.as_str())
            .collect::<Vec<_>>(),
        "presets": scene
            .presets
            .iter()
            .map(|preset| preset.id.as_str())
            .collect::<Vec<_>>(),
        "layers": scene.layers.iter().map(layer_summary).collect::<Vec<_>>(),
        "programs": module
            .programs
            .iter()
            .map(|program| {
                json!({
                    "layer": program.layer.as_str(),
                    "role": program.role.key(),
                    "loop_nesting": program.loop_nesting,
                    "trip_product": program.trip_product,
                    "nodes": program.node_count,
                    "capabilities": program
                        .capabilities
                        .iter()
                        .map(|capability| capability.key())
                        .collect::<Vec<_>>(),
                    "parameters_read": program.param_reads.iter().collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>(),
    })
}

/// Writes the generated `@asciiwall/sdk` package into `out`, or with `check` compares `out`
/// with it.
pub fn sdk_types(out: &Path, check: bool) -> Result<Report, CliError> {
    let files = ascii_author::sdk_types::files().map_err(|error| {
        CliError::dynamic(
            15,
            "scene.sdk-types-internal",
            "internal",
            format!("cannot render the SDK types: {error}"),
        )
    })?;
    let shown = display_name(out);
    if let Ok(metadata) = fs::symlink_metadata(out)
        && !metadata.is_dir()
    {
        return Err(CliError::validation(
            "--out must be a directory (or a path to create)",
        ));
    }
    let names: Vec<&str> = files.iter().map(|file| file.name).collect();
    if check {
        let mut stale = Vec::new();
        for file in &files {
            match fs::read(out.join(file.name)) {
                Ok(bytes) if bytes == file.contents.as_bytes() => {}
                Ok(_) => stale.push(format!("{} differs", file.name)),
                Err(_) => stale.push(format!("{} is missing", file.name)),
            }
        }
        if !stale.is_empty() {
            let mut error = CliError::dynamic(
                3,
                "scene.sdk-types-stale",
                "validation",
                format!(
                    "{shown} is out of date with this compiler: {}; rewrite it with `asciiwall scene sdk-types --out {shown}`",
                    stale.join(", ")
                ),
            );
            error.result = Some(json!({ "out": shown, "stale": stale }));
            return Err(error);
        }
        return Ok(Report {
            command: "scene.sdk-types",
            human: format!("{shown} matches the SDK types of this compiler\n"),
            json: json!({ "out": shown, "files": names, "written": false, "version": ascii_author::sdk_types::PACKAGE_VERSION }),
        });
    }
    fs::create_dir_all(out)
        .map_err(|error| io_error("cannot create the output directory", &error))?;
    for file in &files {
        fs::write(out.join(file.name), file.contents.as_bytes())
            .map_err(|error| io_error("cannot write the SDK types", &error))?;
    }
    Ok(Report {
        command: "scene.sdk-types",
        human: format!("wrote {} SDK files to {shown}\n", files.len()),
        json: json!({ "out": shown, "files": names, "written": true, "version": ascii_author::sdk_types::PACKAGE_VERSION }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(max_source_bytes: usize) -> TsLimits {
        TsLimits {
            max_source_bytes,
            ..TsLimits::DEFAULT
        }
    }

    #[test]
    fn oversized_file_is_rejected_by_size_before_reading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.ts");
        fs::write(&path, vec![b' '; 65]).unwrap();
        let error = check_with(&path, &limits(64), &CancellationToken::new()).unwrap_err();
        assert_eq!(error.code, "scene.check-failed");
        assert_eq!(error.exit, 3);
        let result = error.result.unwrap();
        assert_eq!(result["diagnostics"][0]["code"], "SDK-TS012");
        assert!(
            result["diagnostics"][0]["message"]
                .as_str()
                .unwrap()
                .contains("source is 65 bytes; the limit is 64 bytes")
        );
    }

    #[test]
    fn cancellation_before_the_run_reports_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.ts");
        fs::write(&path, "export default 1;\n").unwrap();
        let token = CancellationToken::new();
        token.cancel();
        let error = check_with(&path, &TsLimits::DEFAULT, &token).unwrap_err();
        assert_eq!(error.exit, 10);
        assert_eq!(error.category, "cancelled");
    }

    #[test]
    fn directories_are_not_scene_sources() {
        let dir = tempfile::tempdir().unwrap();
        let error =
            check_with(dir.path(), &TsLimits::DEFAULT, &CancellationToken::new()).unwrap_err();
        assert_eq!(error.code, "cli.validation");
    }

    #[test]
    fn failure_text_caps_long_reports() {
        let text = "x\n".repeat(10);
        let file = SourceFile::new("scene.ts", &text);
        let diagnostics: Vec<Diagnostic> = (0..200)
            .map(|index| {
                Diagnostic::error(
                    ascii_author::Code::Ts002,
                    ascii_author::Span::new(0, 1),
                    format!("diagnostic number {index} with a long explanatory message"),
                )
            })
            .collect();
        let rendered = failure_text("scene.ts", 200, &diagnostics, &file);
        assert!(rendered.len() < HUMAN_MESSAGE_BUDGET + 400);
        assert!(rendered.contains("not shown; use --json"));
        assert!(rendered.ends_with("(200 errors)"));
    }
}
