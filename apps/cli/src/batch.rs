//! `asciiwall batch` (QA-122 EC-107): convert many images with per-item outcomes.
//!
//! Every item runs the exact `convert` path: its argument vector is parsed by the same clap
//! definition (so defaults, validation and explicit-flag tracking are identical) and executed by
//! the same engine, including atomic publication (a failed item never leaves a partial output
//! and never replaces an existing file). One bad item never hides another's outcome. The process
//! exit status is the deterministic batch precedence of [`crate::error::batch_exit`]: zero only
//! when every item succeeded. Cancellation stops before the next item; items already completed
//! stay listed in `completed_outputs`.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ascii_core::CancellationToken;
use clap::{CommandFactory as _, FromArgMatches as _};
use serde_json::{Value, json};

use crate::arguments::{BatchArgs, Cli, Format};
use crate::diagnostic::CliError;
use crate::error::{BatchOutcome, ExitCategory, batch_exit, sanitize_text};
use crate::{ExecutionError, execute, explicit_convert_flags};

/// Most inputs one batch accepts.
pub const MAX_BATCH_ITEMS: usize = 256;

/// Global options forwarded to every item.
pub(crate) struct Globals<'a> {
    pub json: bool,
    pub quiet: bool,
    pub offline: bool,
    pub no_color: bool,
    pub config: Option<&'a Path>,
    pub data_root: Option<&'a Path>,
}

struct Item {
    index: usize,
    input: String,
    output: Option<String>,
    result: Result<(), CliError>,
}

const fn extension(format: Format) -> &'static str {
    match format {
        Format::Txt => "txt",
        Format::Ansi => "ans",
        Format::Png => "png",
    }
}

const fn format_flag(format: Format) -> &'static str {
    match format {
        Format::Txt => "txt",
        Format::Ansi => "ansi",
        Format::Png => "png",
    }
}

/// Display text for a path: its final component only, never a local directory.
fn display_name(path: &Path) -> String {
    sanitize_text(
        &path
            .file_name()
            .map_or_else(|| "(unnamed)".into(), OsStr::to_string_lossy),
    )
}

/// Output-name collision key: case-insensitive, as on Windows file systems.
fn collision_key(name: &str) -> String {
    name.to_lowercase()
}

fn reject_passthrough(arguments: &[OsString]) -> Result<(), CliError> {
    for argument in arguments {
        let text = argument.to_string_lossy();
        let name = text.split('=').next().unwrap_or_default();
        if matches!(
            name,
            "--output" | "--format" | "--json" | "--data-root" | "--config" | "--offline"
        ) {
            return Err(CliError::usage(
                "batch sets --output and --format per item and global options before `batch`; \
                 pass only conversion options after --",
            ));
        }
    }
    Ok(())
}

fn item_argv(
    globals: &Globals<'_>,
    request: &BatchArgs,
    input: &Path,
    output: &Path,
) -> Vec<OsString> {
    let mut argv: Vec<OsString> = vec!["asciiwall".into(), "--json".into()];
    if globals.offline {
        argv.push("--offline".into());
    }
    if globals.no_color {
        argv.push("--no-color".into());
    }
    if let Some(config) = globals.config {
        argv.push("--config".into());
        argv.push(config.as_os_str().to_owned());
    }
    if let Some(root) = globals.data_root {
        argv.push("--data-root".into());
        argv.push(root.as_os_str().to_owned());
    }
    argv.push("convert".into());
    argv.push(input.as_os_str().to_owned());
    argv.push("--output".into());
    argv.push(output.as_os_str().to_owned());
    argv.push("--format".into());
    argv.push(format_flag(request.format).into());
    if request.overwrite {
        argv.push("--overwrite".into());
    }
    argv.extend(request.convert_args.iter().cloned());
    argv
}

fn run_item(argv: Vec<OsString>, cancellation: &Arc<CancellationToken>) -> Result<(), CliError> {
    let matches = Cli::command()
        .try_get_matches_from(argv)
        .map_err(|_| CliError::usage("invalid conversion options for this item"))?;
    let explicit = explicit_convert_flags(&matches);
    let cli = Cli::from_arg_matches(&matches)
        .map_err(|_| CliError::usage("invalid conversion options for this item"))?;
    // The item's own status object is discarded; the batch reports one aggregate object.
    let mut sink = Vec::new();
    match execute(cli, explicit, cancellation, &mut sink) {
        Ok(()) => Ok(()),
        Err(ExecutionError::Cli(error) | ExecutionError::SuccessStatus(error)) => Err(error),
    }
}

fn item_json(item: &Item) -> Value {
    match &item.result {
        Ok(()) => json!({
            "index": item.index,
            "input": item.input,
            "status": "ok",
            "exit": 0,
            "output": item.output,
        }),
        Err(error) => json!({
            "index": item.index,
            "input": item.input,
            "status": "error",
            "exit": error.exit,
            "category": error.category,
            "code": error.code,
            "message": sanitize_text(&error.message),
            "output": Value::Null,
        }),
    }
}

/// Runs the batch and reports per-item outcomes plus the aggregate status.
pub(crate) fn run(
    request: &BatchArgs,
    globals: &Globals<'_>,
    cancellation: &Arc<CancellationToken>,
    stdout: &mut impl Write,
) -> Result<(), CliError> {
    if request.inputs.is_empty() {
        return Err(CliError::usage("batch needs at least one input"));
    }
    if request.inputs.len() > MAX_BATCH_ITEMS {
        return Err(CliError::usage("batch accepts at most 256 inputs"));
    }
    reject_passthrough(&request.convert_args)?;
    if !request.output_dir.is_dir() {
        return Err(CliError::usage(
            "--output-dir must be an existing directory",
        ));
    }

    let mut items = Vec::with_capacity(request.inputs.len());
    let mut names = BTreeSet::new();
    let mut outcome = BatchOutcome::default();
    for (index, input) in request.inputs.iter().enumerate() {
        let input_name = display_name(input);
        if cancellation.is_cancelled() {
            items.push(Item {
                index,
                input: input_name,
                output: None,
                result: Err(CliError::cancelled("batch cancelled before this item")),
            });
            outcome.failures.push(ExitCategory::Cancelled);
            continue;
        }
        let stem = input
            .file_stem()
            .map_or_else(|| "output".into(), OsStr::to_string_lossy)
            .into_owned();
        let output_name = format!("{stem}.{}", extension(request.format));
        let result = if names.insert(collision_key(&output_name)) {
            let output: PathBuf = request.output_dir.join(&output_name);
            run_item(item_argv(globals, request, input, &output), cancellation)
        } else {
            Err(CliError::usage(
                "output name collides with an earlier item in this batch",
            ))
        };
        match &result {
            Ok(()) => outcome.completed_outputs.push(output_name.clone()),
            Err(error) => outcome
                .failures
                .push(ExitCategory::from_exit_code(error.exit).unwrap_or(ExitCategory::Internal)),
        }
        let ok = result.is_ok();
        items.push(Item {
            index,
            input: input_name,
            output: ok.then_some(output_name),
            result,
        });
    }
    outcome.cancelled_before_commit =
        cancellation.is_cancelled() && outcome.completed_outputs.is_empty();

    let succeeded = items.iter().filter(|item| item.result.is_ok()).count();
    let failed = items.len() - succeeded;
    if !globals.json && !globals.quiet {
        for item in &items {
            let line = match &item.result {
                Ok(()) => format!(
                    "ok    [{}] {} -> {}",
                    item.index,
                    item.input,
                    item.output.as_deref().unwrap_or_default()
                ),
                Err(error) => format!(
                    "error [{}] {}: {} ({})",
                    item.index,
                    item.input,
                    sanitize_text(&error.message),
                    error.code
                ),
            };
            writeln!(stdout, "{line}").map_err(|_| CliError::io("cannot write batch output"))?;
        }
    }
    let result = json!({
        "items": items.iter().map(item_json).collect::<Vec<_>>(),
        "total": items.len(),
        "succeeded": succeeded,
        "failed": failed,
        "completed_outputs": outcome.completed_outputs,
    });
    let aggregate = batch_exit(&outcome);
    if aggregate == ExitCategory::Ok {
        if globals.json {
            let status = json!({
                "schema_version": 1,
                "command": "batch",
                "status": "ok",
                "result": result,
            });
            serde_json::to_writer(&mut *stdout, &status)
                .map_err(|_| CliError::io("cannot write batch status"))?;
            writeln!(stdout)
                .and_then(|()| stdout.flush())
                .map_err(|_| CliError::io("cannot write batch status"))?;
        } else if !globals.quiet {
            writeln!(
                stdout,
                "batch complete: {succeeded} of {} items converted",
                items.len()
            )
            .map_err(|_| CliError::io("cannot write batch output"))?;
        }
        return Ok(());
    }
    let mut error = CliError::dynamic(
        aggregate.exit_code(),
        if aggregate == ExitCategory::Cancelled {
            "batch.cancelled"
        } else {
            "batch.items-failed"
        },
        aggregate.name(),
        format!("{failed} of {} batch items failed", items.len()),
    );
    error.result = Some(result);
    Err(error)
}
