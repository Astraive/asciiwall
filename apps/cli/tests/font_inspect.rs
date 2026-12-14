//! `asciiwall font inspect` consumes the engine's repertoire inspection end to end.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ascii_convert::{GlyphConfig, build_glyph_preview};
use ascii_core::{Budget, CancellationToken};
use serde_json::Value;

#[allow(dead_code)]
#[path = "../../../crates/ascii-convert/tests/support/mod.rs"]
mod support;

use support::repertoire_font::{complete_repertoire_font, sparse_ascii_font};

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn font(&self, name: &str, bytes: &[u8]) -> PathBuf {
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

fn inspect_json(font: &Path, extra: &[&str]) -> (Output, Value) {
    let mut args: Vec<&OsStr> = vec![
        OsStr::new("--json"),
        OsStr::new("font"),
        OsStr::new("inspect"),
        OsStr::new("--font"),
        font.as_os_str(),
    ];
    args.extend(extra.iter().map(OsStr::new));
    let output = run(args);
    let value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    (output, value)
}

fn entries(value: &Value) -> &Vec<Value> {
    value["result"]["entries"].as_array().unwrap()
}

#[test]
fn ascii_preset_reports_every_entry_with_engine_identical_coverage() {
    let fixture = Fixture::new();
    let font = fixture.font("complete.ttf", &complete_repertoire_font(None));
    let (output, value) = inspect_json(&font, &["--preset", "ascii"]);
    assert_eq!(
        code(&output),
        0,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(value["command"], "font");
    assert_eq!(value["status"], "ok");
    let list = entries(&value);
    assert_eq!(list.len(), 95);
    assert_eq!(value["result"]["summary"]["rejected"], 0);
    assert_eq!(value["result"]["summary"]["available"], 95);

    let engine = build_glyph_preview(
        &complete_repertoire_font(None),
        'A',
        &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
        &Budget::new(1024, 128 * 1024 * 1024, 200_000_000),
        &CancellationToken::new(),
    )
    .unwrap();
    let a = list.iter().find(|entry| entry["glyph"] == "A").unwrap();
    assert_eq!(a["codepoint"], "U+0041");
    assert_eq!(a["status"], "available");
    let expected = (f64::from(engine.mean_coverage().unwrap()) * 1e6).round() / 1e6;
    assert_eq!(a["coverage"].as_f64().unwrap(), expected);

    // Space stays in the list, available and blank.
    let space = list
        .iter()
        .find(|entry| entry["codepoint"] == "U+0020")
        .unwrap();
    assert_eq!(space["status"], "available");
    assert_eq!(space["coverage"].as_f64().unwrap(), 0.0);
}

#[test]
fn rejected_entries_are_reported_by_codepoint_without_echoing_control_sequences() {
    let fixture = Fixture::new();
    let font = fixture.font("complete.ttf", &complete_repertoire_font(None));
    let hostile = "A\u{1b}]52;c;secret\u{7}A\u{754c}\u{202e}";
    let output = run([
        OsStr::new("font"),
        OsStr::new("inspect"),
        OsStr::new("--font"),
        font.as_os_str(),
        OsStr::new("--charset"),
        OsStr::new(hostile),
    ]);
    assert_eq!(
        code(&output),
        0,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains('\u{1b}'));
    assert!(!text.contains('\u{7}'));
    assert!(!text.contains('\u{202e}'));
    assert!(!text.contains('\u{754c}'));
    assert!(
        text.contains("U+001B rejected unsupported-scalar (entry 1)"),
        "{text}"
    );
    assert!(
        text.contains("U+0007 rejected unsupported-scalar"),
        "{text}"
    );
    assert!(text.contains("rejected duplicate-scalar"), "{text}");
    assert!(
        text.contains("U+754C rejected unsupported-scalar"),
        "{text}"
    );
    assert!(
        text.contains("U+202E rejected unsupported-scalar"),
        "{text}"
    );
    assert!(text.contains("U+0041 'A' available coverage="), "{text}");
    assert!(text.lines().last().unwrap().starts_with("summary: "));
}

#[test]
fn json_reports_reasons_and_never_a_glyph_for_rejected_entries() {
    let fixture = Fixture::new();
    let font = fixture.font("complete.ttf", &complete_repertoire_font(None));
    let (output, value) = inspect_json(&font, &["--charset", "A\u{1b}A"]);
    assert_eq!(code(&output), 0);
    let list = entries(&value);
    assert_eq!(list.len(), 3);
    assert_eq!(list[1]["status"], "rejected");
    assert_eq!(list[1]["reason"], "unsupported-scalar");
    assert_eq!(list[1]["index"], 1);
    assert!(list[1].get("glyph").is_none());
    assert_eq!(list[2]["reason"], "duplicate-scalar");
    assert_eq!(value["result"]["summary"]["rejected"], 2);
    assert!(!String::from_utf8_lossy(&output.stdout).contains('\u{1b}'));
}

#[test]
fn unavailable_invisible_and_multi_cell_states_are_explicit() {
    let fixture = Fixture::new();
    let sparse = fixture.font("sparse.ttf", &sparse_ascii_font());
    let (_, value) = inspect_json(&sparse, &["--charset", "AC"]);
    assert_eq!(entries(&value)[1]["status"], "unavailable");
    assert!(entries(&value)[1]["coverage"].is_null());

    let complete = fixture.font("complete.ttf", &complete_repertoire_font(None));
    let (output, value) = inspect_json(&complete, &["--preset", "braille"]);
    assert_eq!(code(&output), 0);
    assert_eq!(entries(&value).len(), 256);
    assert_eq!(entries(&value)[0]["codepoint"], "U+2800");
    assert_eq!(entries(&value)[0]["status"], "invisible");
    assert_eq!(value["result"]["summary"]["invisible"], 1);
    assert_eq!(value["result"]["summary"]["available"], 255);

    let wide = fixture.font("wide.ttf", &complete_repertoire_font(Some('A')));
    let (_, value) = inspect_json(&wide, &["--charset", "AB"]);
    assert_eq!(entries(&value)[0]["status"], "multi-cell");
    assert_eq!(entries(&value)[1]["status"], "available");
}

#[test]
fn masks_are_printable_ascii_pictures_of_the_cell() {
    let fixture = Fixture::new();
    let font = fixture.font("complete.ttf", &complete_repertoire_font(None));
    let (_, value) = inspect_json(&font, &["--charset", "\u{2588} ", "--masks"]);
    let full = &entries(&value)[0];
    let rows = full["mask"].as_array().unwrap();
    assert_eq!(rows.len(), 12);
    for row in rows {
        let row = row.as_str().unwrap();
        assert_eq!(row.chars().count(), 8);
        assert!(row.chars().all(|symbol| " .:+#".contains(symbol)));
    }
    assert!(rows.iter().any(|row| row.as_str().unwrap().contains('#')));
    let space = &entries(&value)[1];
    assert!(
        space["mask"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row.as_str().unwrap().trim().is_empty())
    );

    let output = run([
        OsStr::new("font"),
        OsStr::new("inspect"),
        OsStr::new("--font"),
        font.as_os_str(),
        OsStr::new("--charset"),
        OsStr::new("\u{2588}"),
        OsStr::new("--masks"),
    ]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        text.lines().filter(|line| line.starts_with("  |")).count(),
        12
    );
}

#[test]
fn strict_mode_fails_with_the_report_attached_and_clean_input_passes() {
    let fixture = Fixture::new();
    let font = fixture.font("complete.ttf", &complete_repertoire_font(None));
    let (output, value) = inspect_json(&font, &["--charset", "A\u{1b}", "--strict"]);
    assert_eq!(code(&output), 3);
    assert_eq!(value["status"], "error");
    assert_eq!(value["error"]["code"], "cli.validation");
    assert_eq!(value["result"]["summary"]["rejected"], 1);
    let (output, _) = inspect_json(&font, &["--charset", "AB ", "--strict"]);
    assert_eq!(code(&output), 0);
}

#[test]
fn request_and_resource_errors_have_stable_exit_codes() {
    let fixture = Fixture::new();
    let font = fixture.font("complete.ttf", &complete_repertoire_font(None));
    let (output, _) = inspect_json(&font, &[]);
    assert_eq!(code(&output), 2, "neither charset nor preset");
    let (output, _) = inspect_json(&font, &["--charset", "A", "--preset", "ascii"]);
    assert_eq!(code(&output), 2, "both charset and preset");
    let (output, _) = inspect_json(&font, &["--charset", "A", "--baseline", "99"]);
    assert_eq!(code(&output), 2, "baseline beyond the cell");
    let (output, _) = inspect_json(&font, &["--charset", &"A".repeat(5000)]);
    assert_eq!(code(&output), 11, "entry limit");
    let (output, _) = inspect_json(&font, &["--charset", ""]);
    assert_eq!(code(&output), 0, "an empty candidate list inspects nothing");

    let missing = fixture.dir.path().join("missing.ttf");
    let (output, value) = inspect_json(&missing, &["--charset", "A"]);
    assert_eq!(code(&output), 8);
    let message = value["error"]["message"].as_str().unwrap();
    assert!(!message.contains(&*missing.to_string_lossy()));
    let broken = fixture.font("broken.ttf", b"not a font");
    let (output, _) = inspect_json(&broken, &["--charset", "A"]);
    assert_eq!(code(&output), 3);
    let (output, _) = inspect_json(fixture.dir.path(), &["--charset", "A"]);
    assert_eq!(code(&output), 3, "directory is not a regular file");
}

#[test]
fn offline_and_config_fail_closed_for_font_inspection() {
    let fixture = Fixture::new();
    let font = fixture.font("complete.ttf", &complete_repertoire_font(None));
    for flag in [["--offline", ""], ["--config", "settings.toml"]] {
        let mut args: Vec<&OsStr> = vec![OsStr::new(flag[0])];
        if !flag[1].is_empty() {
            args.push(OsStr::new(flag[1]));
        }
        args.extend([
            OsStr::new("font"),
            OsStr::new("inspect"),
            OsStr::new("--font"),
            font.as_os_str(),
            OsStr::new("--charset"),
            OsStr::new("A"),
        ]);
        let output = run(args);
        assert_eq!(code(&output), 4, "{flag:?}");
        assert!(output.stdout.is_empty());
    }
}
