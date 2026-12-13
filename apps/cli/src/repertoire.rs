//! `font inspect`: the headless repertoire editor consumer.
//!
//! Reports every entry of a candidate strict single-cell repertoire against a local font using
//! the engine's `inspect_repertoire`: the rasterized preview and coverage the matcher uses,
//! explicit unavailable/invisible/multi-cell states, space preserved, and a reason for each
//! rejected entry. Rejected scalars are reported by code point only and never echoed, so a
//! control sequence in `--charset` cannot reach the terminal through this command.

use std::io::Write;
use std::path::Path;

use ascii_convert::{
    GlyphConfig, GlyphPreview, GlyphPreviewStatus, GlyphRepertoire, GlyphRepertoirePreset,
    MAX_INSPECTED_ENTRIES, RepertoireEntryReport, inspect_repertoire,
};
use ascii_core::{CancellationToken, GlyphFailureReason};
use serde_json::{Value, json};

use crate::arguments::{Color, FontInspectArgs, Format, Matcher, RepertoirePreset};
use crate::diagnostic::CliError;
use crate::font::read_font_bytes;
use crate::{ExecutionError, conversion_budget, font_error, write_success_status};

/// Entries that are not usable as-is, grouped for the summary.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Summary {
    entries: usize,
    available: usize,
    unavailable: usize,
    invisible: usize,
    multi_cell: usize,
    rejected: usize,
}

impl Summary {
    const fn clean(&self) -> bool {
        self.entries == self.available
    }

    fn to_json(self) -> Value {
        json!({
            "entries": self.entries,
            "available": self.available,
            "unavailable": self.unavailable,
            "invisible": self.invisible,
            "multi_cell": self.multi_cell,
            "rejected": self.rejected,
        })
    }
}

pub(crate) fn run(
    request: &FontInspectArgs,
    json: bool,
    offline: bool,
    config: Option<&Path>,
    cancellation: &CancellationToken,
    stdout: &mut impl Write,
) -> Result<(), ExecutionError> {
    if request.font.as_os_str().is_empty() {
        return Err(CliError::usage("font path must not be empty").into());
    }
    crate::reject_unsupported_globals(offline, config, "font")?;
    let entries = candidate_entries(request)?;
    let geometry = GlyphConfig::new(
        request.raster_size,
        request.cell_width,
        request.cell_height,
        request.baseline,
    )
    .map_err(|_| CliError::usage("cell geometry is invalid: baseline must not exceed the cell height and the raster size must be finite and at most 4096"))?;
    if cancellation.is_cancelled() {
        return Err(CliError::cancelled("font inspection was cancelled").into());
    }

    let budget = conversion_budget(Color::Mono, Matcher::Density, Format::Txt);
    let font = read_font_bytes(&request.font, &budget, cancellation).map_err(font_error)?;
    let reports = inspect_repertoire(&font, &entries, &geometry, &budget, cancellation)
        .map_err(|error| font_error(crate::font::FontLoadError::Engine(error)))?;

    let mut summary = Summary::default();
    for report in &reports {
        summary.entries += 1;
        match report {
            RepertoireEntryReport::Accepted(preview) => match preview.status() {
                GlyphPreviewStatus::Available => summary.available += 1,
                GlyphPreviewStatus::Unavailable => summary.unavailable += 1,
                GlyphPreviewStatus::Invisible => summary.invisible += 1,
                GlyphPreviewStatus::MultiCell => summary.multi_cell += 1,
            },
            RepertoireEntryReport::Rejected { .. } => summary.rejected += 1,
        }
    }
    let result = json!({
        "cell": { "width": request.cell_width, "height": request.cell_height },
        "raster_size": request.raster_size,
        "summary": summary.to_json(),
        "entries": reports
            .iter()
            .map(|report| entry_json(report, request.masks))
            .collect::<Vec<_>>(),
    });
    if request.strict && !summary.clean() {
        return Err(ExecutionError::Cli(CliError {
            result: Some(result),
            ..CliError::validation(
                "repertoire has rejected, unavailable, invisible or multi-cell entries",
            )
        }));
    }
    if json {
        write_success_status(
            stdout,
            &json!({
                "schema_version": 1,
                "command": "font",
                "status": "ok",
                "result": result,
            }),
        )
        .map_err(ExecutionError::SuccessStatus)?;
    } else {
        write_human(stdout, request, &reports, summary).map_err(|_| {
            ExecutionError::SuccessStatus(CliError::io("cannot write repertoire report"))
        })?;
    }
    Ok(())
}

fn candidate_entries(request: &FontInspectArgs) -> Result<String, CliError> {
    let entries = match (&request.charset, request.preset) {
        (Some(_), Some(_)) => {
            return Err(CliError::usage(
                "use either --charset or --preset, not both",
            ));
        }
        (Some(charset), None) => charset.clone(),
        (None, Some(preset)) => {
            let preset = match preset {
                RepertoirePreset::Ascii => GlyphRepertoirePreset::PrintableAscii,
                RepertoirePreset::Blocks => GlyphRepertoirePreset::BlockElements,
                RepertoirePreset::Braille => GlyphRepertoirePreset::BraillePatterns,
                RepertoirePreset::All => GlyphRepertoirePreset::AllSupported,
            };
            GlyphRepertoire::from_preset(preset)
                .map_err(|_| CliError::validation("the curated repertoire is unavailable"))?
                .characters()
                .iter()
                .collect()
        }
        (None, None) => {
            return Err(CliError::usage("specify --charset or --preset"));
        }
    };
    if entries.chars().take(MAX_INSPECTED_ENTRIES + 1).count() > MAX_INSPECTED_ENTRIES {
        return Err(CliError::resource(
            "charset exceeds the repertoire inspection entry limit",
        ));
    }
    Ok(entries)
}

const fn status_name(status: GlyphPreviewStatus) -> &'static str {
    match status {
        GlyphPreviewStatus::Available => "available",
        GlyphPreviewStatus::Unavailable => "unavailable",
        GlyphPreviewStatus::Invisible => "invisible",
        GlyphPreviewStatus::MultiCell => "multi-cell",
    }
}

const fn reason_name(reason: GlyphFailureReason) -> &'static str {
    match reason {
        GlyphFailureReason::UnsupportedScalar => "unsupported-scalar",
        GlyphFailureReason::DuplicateScalar => "duplicate-scalar",
        GlyphFailureReason::GlyphUnavailable => "glyph-unavailable",
        GlyphFailureReason::MultiCellMetrics => "multi-cell-metrics",
    }
}

fn codepoint(character: char) -> String {
    format!("U+{:04X}", u32::from(character))
}

/// Six decimal places keep reports stable across platforms without implying more precision than
/// the 8-bit mask carries.
fn coverage_value(coverage: f32) -> f64 {
    (f64::from(coverage) * 1_000_000.0).round() / 1_000_000.0
}

/// Coverage ramp for the optional mask picture; every symbol is printable ASCII.
const fn mask_symbol(coverage: u8) -> char {
    match coverage {
        0 => ' ',
        1..=63 => '.',
        64..=127 => ':',
        128..=191 => '+',
        _ => '#',
    }
}

fn mask_rows(preview: &GlyphPreview) -> Option<Vec<String>> {
    let mask = preview.mask()?;
    let width = usize::try_from(preview.cell_width()).ok()?;
    Some(
        mask.chunks_exact(width)
            .map(|row| row.iter().copied().map(mask_symbol).collect())
            .collect(),
    )
}

fn entry_json(report: &RepertoireEntryReport, masks: bool) -> Value {
    match report {
        RepertoireEntryReport::Accepted(preview) => {
            let character = preview.character();
            let mut entry = json!({
                "codepoint": codepoint(character),
                "glyph": character.to_string(),
                "status": status_name(preview.status()),
                "coverage": preview.mean_coverage().map(coverage_value),
                "advance": preview.metrics().map(|metrics| coverage_value(metrics.advance())),
            });
            if masks && let Some(rows) = mask_rows(preview) {
                entry["mask"] = json!(rows);
            }
            entry
        }
        RepertoireEntryReport::Rejected {
            index,
            character,
            reason,
        } => json!({
            "codepoint": codepoint(*character),
            "index": index,
            "status": "rejected",
            "reason": reason_name(*reason),
        }),
    }
}

fn write_human(
    stdout: &mut impl Write,
    request: &FontInspectArgs,
    reports: &[RepertoireEntryReport],
    summary: Summary,
) -> std::io::Result<()> {
    writeln!(
        stdout,
        "repertoire inspection: {} entries, cell {}x{}, raster size {}",
        summary.entries, request.cell_width, request.cell_height, request.raster_size
    )?;
    for report in reports {
        match report {
            RepertoireEntryReport::Accepted(preview) => {
                let character = preview.character();
                match preview.mean_coverage() {
                    Some(coverage) => writeln!(
                        stdout,
                        "{} '{}' {} coverage={coverage:.4}",
                        codepoint(character),
                        character,
                        status_name(preview.status()),
                    )?,
                    None => writeln!(
                        stdout,
                        "{} '{}' {}",
                        codepoint(character),
                        character,
                        status_name(preview.status()),
                    )?,
                }
                if request.masks
                    && let Some(rows) = mask_rows(preview)
                {
                    for row in rows {
                        writeln!(stdout, "  |{row}|")?;
                    }
                }
            }
            RepertoireEntryReport::Rejected {
                index,
                character,
                reason,
            } => writeln!(
                stdout,
                "{} rejected {} (entry {index})",
                codepoint(*character),
                reason_name(*reason),
            )?,
        }
    }
    writeln!(
        stdout,
        "summary: available={} unavailable={} invisible={} multi-cell={} rejected={}",
        summary.available,
        summary.unavailable,
        summary.invisible,
        summary.multi_cell,
        summary.rejected
    )?;
    stdout.flush()
}
