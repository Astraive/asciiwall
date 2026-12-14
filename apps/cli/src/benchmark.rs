//! `benchmark`: runs only what was explicitly requested through the shared density engine and
//! writes local, machine-readable evidence.
//!
//! The evidence records what was measured on this machine and carries no baseline, target, or
//! pass/fail verdict; it is not a performance claim.

use std::fs;
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::Path;
use std::time::Instant;

use ascii_convert::{GlyphConfig, GlyphRepertoire, NormalizedRasterResources};
use ascii_core::CancellationToken;
use ascii_media::{DecodeLimits, DecodeResources, decode_image};
use serde_json::{Value, json};

use crate::arguments::{BenchmarkArgs, Color, Format, Matcher};
use crate::diagnostic::CliError;
use crate::font::{load_glyph_table_with_repertoire, open_regular_input_file};
use crate::{
    ExecutionError, conversion_budget, convert, core_error, density_error, font_error,
    image_open_error, output, publish_error, write_success_status,
};

pub(crate) struct Context<'a> {
    pub json: bool,
    pub quiet: bool,
    pub offline: bool,
    pub config: Option<&'a Path>,
    /// `--data-root`, which locates the preset store.
    pub data_root: Option<&'a Path>,
}

const BENCHMARK_REPERTOIRE: &str = " .:-=+*#%@";
/// Grid width when neither `--columns` nor the preset sets one.
const DEFAULT_COLUMNS: u32 = 240;

pub(crate) fn run(
    request: &BenchmarkArgs,
    context: Context<'_>,
    cancellation: &CancellationToken,
    stdout: &mut impl Write,
) -> Result<(), ExecutionError> {
    let Context {
        json,
        quiet,
        offline,
        config,
        data_root,
    } = context;
    if request.source.as_os_str().is_empty()
        || request
            .font
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
        || request
            .output
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
    {
        return Err(CliError::usage("source, font, and output paths must not be empty").into());
    }
    if request.output.is_none() && !json {
        return Err(CliError::usage(
            "specify --output for evidence, or --json to print it on stdout",
        )
        .into());
    }
    if let Some(output) = request.output.as_deref() {
        match fs::symlink_metadata(output) {
            Ok(metadata) if metadata.is_dir() => {
                return Err(CliError::io("output path is a directory").into());
            }
            Ok(_) if !request.overwrite => {
                return Err(CliError::usage(
                    "output already exists; use --overwrite to replace it",
                )
                .into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return Err(CliError::permission("cannot inspect output path").into());
            }
            Err(_) => return Err(CliError::io("cannot inspect output path").into()),
        }
    }
    crate::reject_unsupported_globals(offline, config, "benchmark")?;
    let preset = match request.preset.as_deref() {
        Some(id) => Some(crate::preset::load(
            &crate::package::resolve_roots(data_root)?,
            id,
        )?),
        None => None,
    };
    // An explicit --columns wins over the preset's grid.columns.
    let columns = request
        .columns
        .or_else(|| preset.as_ref().and_then(|preset| preset.columns))
        .unwrap_or(DEFAULT_COLUMNS);
    let repertoire = preset
        .as_ref()
        .and_then(|preset| preset.repertoire.as_deref())
        .unwrap_or(BENCHMARK_REPERTOIRE);
    let font_path = request.font.as_deref().ok_or_else(|| {
        CliError::capability("no built-in font is available; select a local font with --font")
    })?;
    if cancellation.is_cancelled() {
        return Err(CliError::cancelled("benchmark was cancelled").into());
    }

    let budget = conversion_budget(Color::Mono, Matcher::Density, Format::Txt);
    let resources = NormalizedRasterResources::new(budget.max_raster_bytes());
    let repertoire = GlyphRepertoire::new(repertoire)
        .map_err(|_| CliError::validation("benchmark repertoire is invalid"))?;
    let geometry = GlyphConfig::new(8.0, 8, 12, 9)
        .map_err(|_| CliError::validation("configured font geometry is invalid"))?;
    let glyphs =
        load_glyph_table_with_repertoire(font_path, &repertoire, &geometry, &budget, cancellation)
            .map_err(font_error)?;
    let (mut input, _) =
        open_regular_input_file(&request.source, cancellation).map_err(image_open_error)?;
    let limits = DecodeLimits::new(
        budget,
        DecodeResources::new(1, budget.max_frame_bytes()),
        16_384,
        16_384,
        budget.max_raster_bytes(),
        budget.max_frame_bytes(),
    );
    let decoded = decode_image(&mut input, &limits, cancellation).map_err(core_error)?;
    drop(input);
    let columns =
        NonZeroU32::new(columns).ok_or_else(|| CliError::validation("columns must be positive"))?;

    let mut samples = Vec::with_capacity(request.frames as usize);
    let mut grid = (0, 0);
    for iteration in 0..request.warmup + request.frames {
        if cancellation.is_cancelled() {
            return Err(CliError::cancelled("benchmark was cancelled").into());
        }
        let started = Instant::now();
        let converted = convert::monochrome_density(
            decoded.view(),
            &glyphs,
            columns,
            &budget,
            &resources,
            cancellation,
        )
        .map_err(density_error)?
        .into_frame();
        let elapsed = started.elapsed();
        grid = (converted.size().columns(), converted.size().rows());
        if iteration >= request.warmup {
            samples.push(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
        }
    }

    let evidence = evidence(request, columns.get(), preset.as_ref(), grid, &samples);
    let mut text = serde_json::to_vec_pretty(&evidence)
        .map_err(|_| CliError::io("cannot serialize benchmark evidence"))?;
    text.push(b'\n');
    if let Some(destination) = request.output.as_deref() {
        output::publish_file(destination, request.overwrite, cancellation, |file| {
            file.write_all(&text)
        })
        .map_err(publish_error)?;
        if json {
            write_success_status(
                stdout,
                &json!({
                    "schema_version": 1,
                    "command": "benchmark",
                    "status": "ok",
                    "evidence_written": true,
                    "frames": request.frames,
                    "warmup": request.warmup,
                }),
            )
            .map_err(ExecutionError::SuccessStatus)?;
        } else if !quiet {
            let _ = writeln!(io::stderr().lock(), "benchmark evidence written");
        }
    } else {
        write_success_status(
            stdout,
            &json!({
                "schema_version": 1,
                "command": "benchmark",
                "status": "ok",
                "evidence": evidence,
            }),
        )
        .map_err(ExecutionError::SuccessStatus)?;
    }
    Ok(())
}

fn evidence(
    request: &BenchmarkArgs,
    columns: u32,
    preset: Option<&crate::preset::AppliedPreset>,
    grid: (u32, u32),
    samples: &[u64],
) -> Value {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let total: u128 = sorted.iter().map(|sample| u128::from(*sample)).sum();
    json!({
        "schema_version": 1,
        "kind": "asciiwall-local-benchmark-evidence",
        "requested": {
            "stage": "density-conversion",
            "warmup": request.warmup,
            "frames": request.frames,
            "columns": columns,
            "preset": preset.map(crate::preset::AppliedPreset::json),
        },
        "grid": { "columns": grid.0, "rows": grid.1 },
        "samples_ns": samples,
        "summary_ns": {
            "min": sorted.first(),
            "median": sorted.get(sorted.len() / 2),
            "max": sorted.last(),
            "total": total.to_string(),
        },
        "machine": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "logical_cpus": std::thread::available_parallelism().map(|n| n.get()).ok(),
            "cli_version": env!("CARGO_PKG_VERSION"),
        },
        "gpu_used": false,
        "claims": "none",
        "notice": "Local wall-clock measurements of the shared density conversion on this machine only. Not a baseline, target, or performance claim.",
    })
}
