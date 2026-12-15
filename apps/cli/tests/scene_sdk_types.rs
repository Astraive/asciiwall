//! `asciiwall scene sdk-types` writes the `@asciiwall/sdk` type package embedded in the CLI
//! (SDK-008), byte-identical to the checked-in `sdk/asciiwall-sdk`, and `--check` detects drift.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;

const FILES: [&str; 4] = [
    "index.d.ts",
    "package.json",
    "tsconfig.base.json",
    "README.md",
];

fn checked_in() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk/asciiwall-sdk")
}

fn run(args: &[&std::ffi::OsStr]) -> (Output, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .arg("--json")
        .args(args)
        .output()
        .expect("CLI process starts");
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    let value = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
    (output, value)
}

#[test]
fn writes_the_checked_in_package_offline() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("sdk");
    let (output, value) = run(&[
        "scene".as_ref(),
        "sdk-types".as_ref(),
        "--out".as_ref(),
        out.as_os_str(),
    ]);
    assert_eq!(output.status.code(), Some(0), "{value}");
    assert_eq!(value["command"], "scene.sdk-types");
    assert_eq!(value["result"]["written"], true);
    assert_eq!(value["result"]["files"], serde_json::json!(FILES));
    for name in FILES {
        let written = fs::read(out.join(name)).unwrap();
        let expected = fs::read(checked_in().join(name)).unwrap();
        assert_eq!(written, expected, "{name}");
    }

    // `--check` accepts the fresh copy and the checked-in package.
    for target in [out.clone(), checked_in()] {
        let (output, value) = run(&[
            "scene".as_ref(),
            "sdk-types".as_ref(),
            "--out".as_ref(),
            target.as_os_str(),
            "--check".as_ref(),
        ]);
        assert_eq!(output.status.code(), Some(0), "{value}");
        assert_eq!(value["result"]["written"], false);
    }

    // A hand edit and a missing file are reported, and nothing is rewritten.
    let index = out.join("index.d.ts");
    let mut edited = fs::read_to_string(&index).unwrap();
    edited.push_str("export declare function extra(): number;\n");
    fs::write(&index, &edited).unwrap();
    fs::remove_file(out.join("README.md")).unwrap();
    let (output, value) = run(&[
        "scene".as_ref(),
        "sdk-types".as_ref(),
        "--out".as_ref(),
        out.as_os_str(),
        "--check".as_ref(),
    ]);
    assert_eq!(output.status.code(), Some(3), "{value}");
    assert_eq!(value["error"]["code"], "scene.sdk-types-stale");
    assert_eq!(
        value["result"]["stale"],
        serde_json::json!(["index.d.ts differs", "README.md is missing"])
    );
    assert_eq!(fs::read_to_string(&index).unwrap(), edited);
}

#[test]
fn refuses_a_file_as_the_output_directory() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("taken");
    fs::write(&file, b"x").unwrap();
    let (output, value) = run(&[
        "scene".as_ref(),
        "sdk-types".as_ref(),
        "--out".as_ref(),
        file.as_os_str(),
    ]);
    assert_eq!(output.status.code(), Some(3), "{value}");
    assert_eq!(fs::read(&file).unwrap(), b"x");
}
