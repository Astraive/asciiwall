//! `asciiwall batch` argument handling and per-item isolation (QA-122 EC-107 support).

use std::fs;
use std::process::Command;

use serde_json::Value;

fn run(args: &[&std::ffi::OsStr]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .arg("--json")
        .args(args)
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    (
        output.status.code().unwrap(),
        serde_json::from_str(text.trim()).unwrap_or(Value::Null),
    )
}

#[test]
fn missing_output_folder_and_forbidden_passthrough_are_usage_errors() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("a.png");
    fs::write(&input, b"x").unwrap();
    let missing = dir.path().join("absent");
    let (code, value) = run(&[
        "batch".as_ref(),
        input.as_os_str(),
        "--output-dir".as_ref(),
        missing.as_os_str(),
    ]);
    assert_eq!(code, 2, "{value}");
    assert!(!missing.exists(), "batch must not create the output folder");

    for forbidden in ["--output=x.txt", "--format", "--data-root"] {
        let (code, value) = run(&[
            "batch".as_ref(),
            input.as_os_str(),
            "--output-dir".as_ref(),
            dir.path().as_os_str(),
            "--".as_ref(),
            forbidden.as_ref(),
        ]);
        assert_eq!(code, 2, "{forbidden}: {value}");
    }
}

#[test]
fn colliding_output_names_fail_only_the_later_item() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("one");
    let second = dir.path().join("two");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    // Two inputs with the same stem (different folders): the second would overwrite the first.
    fs::write(first.join("same.png"), b"not an image").unwrap();
    fs::write(second.join("Same.png"), b"not an image").unwrap();
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let (code, value) = run(&[
        "batch".as_ref(),
        first.join("same.png").as_os_str(),
        second.join("Same.png").as_os_str(),
        "--output-dir".as_ref(),
        out.as_os_str(),
    ]);
    assert_ne!(code, 0, "{value}");
    let items = value["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[1]["exit"], 2, "{value}");
    assert!(
        items[1]["message"].as_str().unwrap().contains("collides"),
        "{value}"
    );
    // The first item still ran (and failed on its own merits, not because of the second).
    assert_ne!(items[0]["code"], items[1]["code"], "{value}");
    assert!(
        fs::read_dir(&out).unwrap().next().is_none(),
        "no partial output"
    );
}

#[test]
fn help_lists_batch() {
    let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .args(["batch", "--help"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("--output-dir"));
    assert!(help.contains("CONVERT_OPTIONS"));
}
