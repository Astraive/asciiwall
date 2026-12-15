//! CLI-006: frozen machine output and exit taxonomy conformance.
//!
//! Binary-level rows exercise the real executable with redirected streams; the remaining
//! categories are covered by the taxonomy and precedence unit tests in `asciiwall_cli::error`
//! and by the per-command suites named in `docs/cli/exit-codes-and-errors.md`.

use std::process::Command;

use asciiwall_cli::error::{
    BatchOutcome, ExitCategory, MACHINE_SCHEMA_VERSION, batch_exit, error_result, ndjson_record,
};
use serde_json::Value;

struct Run {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run(args: &[&str]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .args(args)
        .output()
        .unwrap();
    Run {
        code: output.status.code().unwrap(),
        stdout: output.stdout,
        stderr: output.stderr,
    }
}

fn parse_single_object(run: &Run) -> Value {
    let text = std::str::from_utf8(&run.stdout).expect("utf-8 stdout");
    assert!(text.ends_with('\n'), "result is newline terminated");
    assert_eq!(text.trim_end().lines().count(), 1, "exactly one object");
    assert!(!run.stdout.contains(&0x1b), "no ANSI on machine stdout");
    serde_json::from_str(text).expect("stdout parses as JSON")
}

/// (args, expected exit, expected category) conformance matrix for the commands that run
/// deterministically on every host without a controller, GPU, network or fixtures.
const MATRIX: &[(&[&str], i32, &str)] = &[
    // config / usage
    (&["--json", "bogus-command"], 2, "usage"),
    (&["--json", "convert"], 2, "usage"),
    (
        &["--json", "config", "get", "nonsense.key"],
        3,
        "validation",
    ),
    // package: missing archive is an I/O failure
    (
        &["--json", "package", "inspect", "does-not-exist.aw"],
        8,
        "io",
    ),
    (
        &["--json", "package", "validate", "does-not-exist.aw"],
        8,
        "io",
    ),
    // scene: a missing TypeScript entry module is an I/O failure
    (&["--json", "scene", "check", "does-not-exist.ts"], 8, "io"),
    // desktop: no controller in this build
    (&["--json", "quit"], 9, "controller"),
    // conversion: capability or I/O failure is deterministic with a missing source/font
    (
        &[
            "--json",
            "font",
            "inspect",
            "--font",
            "missing.ttf",
            "--preset",
            "ascii",
        ],
        8,
        "io",
    ),
];

#[test]
fn command_error_matrix_maps_exact_codes_and_categories() {
    for (args, code, category) in MATRIX {
        let result = run(args);
        assert_eq!(result.code, *code, "{args:?}");
        assert!(
            result.stderr.is_empty(),
            "json mode keeps stderr empty: {args:?}"
        );
        let value = parse_single_object(&result);
        assert_eq!(value["schema_version"], MACHINE_SCHEMA_VERSION, "{args:?}");
        assert_eq!(value["status"], "error", "{args:?}");
        assert_eq!(value["error"]["category"], *category, "{args:?}");
        assert!(
            value["error"]["code"]
                .as_str()
                .is_some_and(|c| !c.is_empty())
        );
        assert_eq!(
            ExitCategory::from_name(category).map(ExitCategory::exit_code),
            Some(u8::try_from(*code).unwrap())
        );
    }
}

#[test]
fn success_is_one_object_with_exit_zero() {
    let result = run(&["--json", "cache", "clear"]);
    assert_eq!(result.code, 0);
    let value = parse_single_object(&result);
    assert_eq!(value["status"], "ok");
    assert_eq!(value["schema_version"], MACHINE_SCHEMA_VERSION);
}

#[test]
fn quiet_never_suppresses_errors_or_changes_the_exit_code() {
    for (args, code, category) in MATRIX {
        let mut quiet = vec!["--quiet"];
        quiet.extend_from_slice(args);
        let loud = run(args);
        let quiet_run = run(&quiet);
        assert_eq!(quiet_run.code, *code, "{quiet:?}");
        assert_eq!(quiet_run.code, loud.code);
        assert_eq!(
            parse_single_object(&quiet_run)["error"]["category"],
            *category
        );
    }
    // Human mode: the error still reaches stderr under --quiet and stdout stays empty.
    let human = run(&["--quiet", "quit"]);
    assert_eq!(human.code, 9);
    assert!(human.stdout.is_empty());
    assert!(!human.stderr.is_empty());
    assert!(!human.stderr.contains(&0x1b));
}

#[test]
fn human_mode_errors_use_stderr_only() {
    let result = run(&["package", "inspect", "does-not-exist.aw"]);
    assert_eq!(result.code, 8);
    assert!(result.stdout.is_empty());
    assert!(!result.stderr.is_empty());
}

#[test]
fn exit_taxonomy_is_frozen() {
    let table: Vec<(u8, &str)> = ExitCategory::ALL
        .iter()
        .map(|c| (c.exit_code(), c.name()))
        .collect();
    assert_eq!(
        table,
        [
            (0, "ok"),
            (2, "usage"),
            (3, "validation"),
            (4, "capability"),
            (5, "permission"),
            (6, "media"),
            (7, "graphics"),
            (8, "io"),
            (9, "controller"),
            (10, "cancelled"),
            (11, "resource-limit"),
            (12, "conflict"),
            (13, "integrity"),
            (14, "network"),
            (15, "internal"),
        ]
    );
}

#[test]
fn competing_batch_failures_resolve_by_precedence_not_order() {
    use ExitCategory::*;
    let cases: &[(&[ExitCategory], ExitCategory)] = &[
        (&[Io, Validation, Internal], Validation),
        (&[Network, Controller, Io], Io),
        (&[Media, Graphics, Capability], Capability),
        (&[Permission, ResourceLimit], ResourceLimit),
        (&[Internal, Integrity, Validation], Integrity),
    ];
    for (failures, expected) in cases {
        for rotation in 0..failures.len() {
            let mut rotated = failures.to_vec();
            rotated.rotate_left(rotation);
            let outcome = BatchOutcome {
                failures: rotated,
                completed_outputs: vec!["a.txt".into()],
                ..BatchOutcome::default()
            };
            assert_eq!(batch_exit(&outcome), *expected);
        }
    }
    let cancelled = BatchOutcome {
        failures: vec![Integrity, Io],
        cancelled_before_commit: true,
        completed_outputs: Vec::new(),
        ..BatchOutcome::default()
    };
    assert_eq!(batch_exit(&cancelled).exit_code(), 10);
}

#[test]
fn partial_archive_is_never_success() {
    let outcome = BatchOutcome {
        partial_archive: true,
        completed_outputs: vec!["original.aw".into()],
        ..BatchOutcome::default()
    };
    assert_ne!(batch_exit(&outcome).exit_code(), 0);
    let value = error_result(
        "package.pack",
        "package.partial-archive",
        batch_exit(&outcome),
        "archive was not completed; the original is preserved",
        Some("assets[0].path"),
        &outcome.completed_outputs,
    );
    assert_eq!(value["completed_outputs"][0], "original.aw");
    assert_eq!(value["error"]["category"], "io");
}

#[test]
fn unknown_error_codes_are_interpreted_by_category() {
    let future = serde_json::json!({
        "schema_version": 1, "command": "x", "status": "error",
        "error": {"code": "future.never-seen", "category": "validation",
                  "message": "localized text", "retryable": false}
    });
    let category = future["error"]["category"].as_str().unwrap();
    assert_eq!(
        ExitCategory::interpret(category, None),
        ExitCategory::Validation
    );
    assert_eq!(
        ExitCategory::interpret("never-seen", Some(250)),
        ExitCategory::Internal
    );
}

#[test]
fn ndjson_records_are_single_line_versioned_and_escape_controls() {
    let payload = serde_json::json!({"note": "line1\nline2\u{1b}[31m", "percent": 50});
    let line = ndjson_record("progress", &payload);
    assert!(line.ends_with('\n'));
    assert_eq!(
        line.matches('\n').count(),
        1,
        "embedded newlines are escaped"
    );
    assert!(!line.contains('\u{1b}'));
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["schema_version"], MACHINE_SCHEMA_VERSION);
    assert_eq!(value["type"], "progress");
    assert_eq!(value["data"]["percent"], 50);
}

#[test]
fn error_text_is_sanitized_and_capped() {
    let hostile = format!("bad\u{1b}]0;title\u{7} input {}", "x".repeat(9000));
    let value = error_result(
        "package.import",
        "package.path-traversal",
        ExitCategory::Validation,
        &hostile,
        Some("assets[2].path"),
        &[],
    );
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("bad input"));
    assert!(message.chars().count() <= 4096);
    assert!(!message.chars().any(char::is_control));
}
