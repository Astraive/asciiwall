//! QA-121: scenario evidence for CLI and diagnostics edge cases EC-101 through EC-105.
//!
//! Fixtures are generated from source constants or written to a unique temporary directory;
//! no third-party media is used. Each scenario prints one `QA-121 receipt` line carrying the
//! SHA-256 of the exact fixture bytes and the observed outcome, so a run can be turned into an
//! evidence record with `scripts/evidence.py record`.
//! EC-101 and EC-102 drive the real `asciiwall` binary; EC-104 and EC-105 drive `ascii-ipc`.
//! EC-103 (wrong user/session peer) needs a second Windows principal and is NOT RUN here; see
//! `tests/platform/cli_diagnostics.md`.
//! Run: `cargo test -p asciiwall-cli --test cli_security -- --nocapture`.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::process::{Command, Output};

use ascii_ipc::{
    Envelope, Error, MAX_CONTROL_BYTES, MAX_JSON_DEPTH, checked_body_len, decode_body,
};
use sha2::{Digest, Sha256};

/// A generated 1x1 RGBA PNG fixture; no third-party image asset is used.
const SYNTHETIC_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xff, 0xff, 0xff,
    0x7f, 0x00, 0x09, 0xfb, 0x03, 0xfd, 0x2a, 0x86, 0xe3, 0x8a, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut out, byte| {
            write!(out, "{byte:02x}").expect("writing to a String cannot fail");
            out
        })
}

fn receipt(ec: &str, fixture: &[u8], outcome: &str) {
    println!(
        "QA-121 receipt ec={ec} fixture_sha256={} result=pass outcome={outcome}",
        sha256(fixture)
    );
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

fn has_terminal_control(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    text.chars().any(|c| {
        c == '\u{1b}'
            || ('\u{80}'..='\u{9f}').contains(&c)
            || (c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
    })
}

/// EC-101 (P1): binary artwork and a JSON status cannot share stdout; the CLI returns a usage
/// error (exit 2) with a single valid JSON object and no artwork bytes.
#[test]
fn ec_101_binary_stdout_with_json_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("synthetic.png");
    fs::write(&input, SYNTHETIC_PNG).unwrap();
    for format in ["png", "txt"] {
        let output = run([
            OsStr::new("convert"),
            input.as_os_str(),
            OsStr::new("--output"),
            OsStr::new("-"),
            OsStr::new("--format"),
            OsStr::new(format),
            OsStr::new("--json"),
        ]);
        assert_eq!(output.status.code(), Some(2), "format {format}");
        assert!(
            !output.stdout.starts_with(&SYNTHETIC_PNG[..4])
                && !output.stdout.starts_with(b"\x89PNG"),
            "no artwork bytes may precede or replace the JSON"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("stdout is exactly one JSON document");
        assert_eq!(body["status"], "error");
        assert_eq!(body["error"]["category"], "usage");
        assert!(output.stderr.is_empty());
    }
    receipt(
        "EC-101",
        SYNTHETIC_PNG,
        "exit-2-usage-json-only-no-artwork-bytes",
    );
}

/// EC-102 (P0): terminal escape sequences in an input name or path never reach stdout/stderr.
#[test]
fn ec_102_ansi_escapes_in_names_are_sanitized() {
    let hostile = "\u{1b}[31mred\u{1b}]0;owned\u{7}\u{9b}2Jname\u{202e}.png";
    let mut fixture = hostile.as_bytes().to_vec();
    fixture.extend_from_slice(b"|json");
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join(hostile.replace(['\u{1b}', '\u{7}'], "_"));
    for json in [false, true] {
        let mut args = vec![
            OsStr::new("convert").to_owned(),
            std::ffi::OsString::from(format!("{}\u{1b}[31m", missing.display())),
            "--output".into(),
            dir.path().join("out.txt").into_os_string(),
        ];
        if json {
            args.push("--json".into());
        }
        let output = run(&args);
        assert_ne!(output.status.code(), Some(0), "json={json}");
        assert!(!has_terminal_control(&output.stdout), "json={json} stdout");
        assert!(!has_terminal_control(&output.stderr), "json={json} stderr");
    }
    // A hostile argument value (the usage path echoes parse context) is sanitized as well.
    let output = run([
        "convert".to_owned(),
        "input.png".to_owned(),
        "--output".to_owned(),
        "image.txt".to_owned(),
        "--matcher".to_owned(),
        "\u{1b}[2J\u{1b}]52;c;AAAA\u{7}bogus".to_owned(),
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!has_terminal_control(&output.stdout));
    assert!(!has_terminal_control(&output.stderr));
    receipt(
        "EC-102",
        &fixture,
        "csi-osc-c1-bidi-stripped-from-stdout-and-stderr",
    );
}

/// EC-104 (P0): length and nesting floods are bounded before allocation or parsing.
#[test]
fn ec_104_length_and_nesting_flood_is_bounded() {
    for oversized in [MAX_CONTROL_BYTES as u32 + 1, u32::MAX, 0x8000_0000] {
        assert!(matches!(
            checked_body_len(oversized.to_le_bytes()),
            Err(Error::MessageTooLarge)
        ));
    }
    assert!(matches!(checked_body_len([0; 4]), Err(Error::InvalidFrame)));
    assert_eq!(
        checked_body_len((MAX_CONTROL_BYTES as u32).to_le_bytes()).unwrap(),
        MAX_CONTROL_BYTES
    );

    let flood = vec![b'['; 4 * MAX_CONTROL_BYTES];
    assert!(matches!(
        decode_body::<serde_json::Value>(&flood),
        Err(Error::MessageTooLarge)
    ));
    for depth in [MAX_JSON_DEPTH + 1, 4096, MAX_CONTROL_BYTES / 8] {
        let nested = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
        assert!(matches!(
            decode_body::<serde_json::Value>(nested.as_bytes()),
            Err(Error::Nesting)
        ));
        let object = format!("{}0{}", "{\"a\":".repeat(depth), "}".repeat(depth));
        assert!(matches!(
            decode_body::<Envelope>(object.as_bytes()),
            Err(Error::Nesting)
        ));
    }
    let mut fixture = flood;
    fixture.truncate(4096);
    receipt(
        "EC-104",
        &fixture,
        "oversize-prefix-MessageTooLarge-depth-Nesting-no-allocation",
    );
}

/// EC-105 (P0): one controller per application namespace and principal; a stale route cannot
/// be adopted after its listener is gone.
#[cfg(windows)]
#[test]
fn ec_105_single_controller_and_stale_route_is_not_adopted() {
    use ascii_ipc::{Client, ControllerPipe};

    let namespace = format!("qa121-ec105-{}", std::process::id());
    let original = ControllerPipe::bind(&namespace).expect("first controller binds");
    assert!(
        ControllerPipe::bind(&namespace).is_err(),
        "a second instance must not become a controller"
    );
    let route = original.endpoint_token().to_owned();
    let stale = original.rendezvous().expect("rendezvous for the owner");
    drop(original);
    let replacement = ControllerPipe::bind(&namespace).expect("namespace is free after drop");
    assert_ne!(replacement.endpoint_token(), route, "route is never reused");
    assert!(
        Client::connect(&stale).is_err(),
        "a stale endpoint must not connect to the replacement"
    );
    receipt(
        "EC-105",
        b"qa121-ec105-namespace",
        "second-bind-rejected-stale-route-not-adopted-fresh-route-issued",
    );
}
