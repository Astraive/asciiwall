//! QA-122: scenario evidence for CLI and diagnostics edge cases EC-106 through EC-110.
//!
//! Hosted by the `asciiwall-cli` crate: `cargo test -p asciiwall-cli --test cli_diagnostics -- --nocapture`.
//! Fixtures are generated from constants in this file or from the shared synthetic font; no
//! third-party media is used. Each scenario prints one `QA-122 receipt` line with the SHA-256 of
//! its fixture bytes so a run can be turned into an evidence record with `scripts/evidence.py`.
//!
//! Scope of this file:
//! - EC-106 and EC-108 run here against the CLI and the shared diagnostics report.
//! - EC-107 is not exercised: the CLI has no batch command yet (see `tests/platform/cli_batch.md`).
//! - EC-109 and EC-110 are exercised by Windows-only `ascii-ipc` process tests, which need native
//!   handles and child processes; this file only pins their names (see `tests/platform/ipc_loss.md`).

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use ascii_core::CancellationToken;
use ascii_runtime::privacy::{
    DiagnosticEntry, DiagnosticValue, DiagnosticsReport, Finding, PathInclusionAck, SensitiveKind,
    scan_for_sensitive,
};
use asciiwall_cli::output::{PublishError, publish_file};
use sha2::{Digest, Sha256};

#[allow(dead_code)]
#[path = "../../crates/ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

const PNG_1X1: &[u8] = &[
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

fn receipt(ec: &str, fixture_hash: &str, outcome: &str) {
    println!("QA-122 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

fn only_entry(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

/// EC-106 (P1): cancellation at each point of the publish transaction keeps the previous target
/// byte-identical and leaves no staging file behind.
#[test]
fn ec_106_cancellation_during_publication_keeps_previous_target_intact() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("export.txt");
    let previous = b"previous export, must survive";
    fs::write(&target, previous).unwrap();

    // Cancelled before the writer runs.
    let token = CancellationToken::new();
    token.cancel();
    let error = publish_file(&target, true, &token, |file| file.write_all(b"never")).unwrap_err();
    assert!(matches!(error, PublishError::Cancelled), "{error:?}");
    assert_eq!(fs::read(&target).unwrap(), previous);
    assert_eq!(only_entry(dir.path()), ["export.txt"]);

    // Cancelled while the writer is mid-stream (the Ctrl+C handler only calls `cancel`).
    let token = CancellationToken::new();
    let error = publish_file(&target, true, &token, |file| {
        file.write_all(b"half of the new export")?;
        token.cancel();
        file.write_all(b"second half")?;
        Ok(())
    })
    .unwrap_err();
    assert!(matches!(error, PublishError::Cancelled), "{error:?}");
    assert_eq!(fs::read(&target).unwrap(), previous);
    assert_eq!(only_entry(dir.path()), ["export.txt"]);

    // Cancelled after a complete write, immediately before the commit.
    let token = CancellationToken::new();
    let error = publish_file(&target, true, &token, |file| {
        file.write_all(b"complete replacement")?;
        token.cancel();
        Ok(())
    })
    .unwrap_err();
    assert!(matches!(error, PublishError::Cancelled), "{error:?}");
    assert_eq!(fs::read(&target).unwrap(), previous);
    assert_eq!(only_entry(dir.path()), ["export.txt"]);

    // A new target is not created by a cancelled export either.
    let fresh = dir.path().join("fresh.txt");
    let token = CancellationToken::new();
    let error = publish_file(&fresh, false, &token, |file| {
        file.write_all(b"x")?;
        token.cancel();
        Ok::<(), io::Error>(())
    })
    .unwrap_err();
    assert!(matches!(error, PublishError::Cancelled), "{error:?}");
    assert!(!fresh.exists());
    assert_eq!(only_entry(dir.path()), ["export.txt"]);

    // The full CLI path with a signal-cancelled token: exit 10 and the target is untouched.
    let source = dir.path().join("source.png");
    let font = dir.path().join("font.ttf");
    let font_bytes = synthetic_font::synthetic_font(false);
    fs::write(&source, PNG_1X1).unwrap();
    fs::write(&font, &font_bytes).unwrap();
    let cancellation = Arc::new(CancellationToken::new());
    cancellation.cancel();
    let args: Vec<OsString> = [
        OsString::from("asciiwall"),
        OsString::from("convert"),
        source.clone().into_os_string(),
        OsString::from("--font"),
        font.into_os_string(),
        OsString::from("--charset"),
        OsString::from(" AB"),
        OsString::from("--output"),
        target.clone().into_os_string(),
        OsString::from("--overwrite"),
    ]
    .into();
    let code = asciiwall_cli::run_with_cancellation(args, &cancellation);
    assert_eq!(
        format!("{code:?}"),
        format!("{:?}", std::process::ExitCode::from(10))
    );
    assert_eq!(fs::read(&target).unwrap(), previous);
    let mut names = only_entry(dir.path());
    names.sort();
    assert_eq!(names, ["export.txt", "font.ttf", "source.png"]);

    let mut fixture = Vec::new();
    fixture.extend_from_slice(PNG_1X1);
    fixture.extend_from_slice(&font_bytes);
    fixture.extend_from_slice(previous);
    receipt(
        "EC-106",
        &sha256(&fixture),
        "cancel-before-mid-and-commit-keep-target; new-target-not-created; cli-exit-10",
    );
}

/// EC-108 (P0): diagnostics redact a sensitive local path by default; the full path appears only
/// in an export that carries the explicit acknowledgement, after a redacted preview.
#[test]
fn ec_108_diagnostics_redact_local_paths_by_default() {
    let secret = r"C:\Users\alice-private\Pictures\family holiday.png";
    let mut report = DiagnosticsReport::new();
    report.record(
        DiagnosticEntry::new("media", "media.decode-failed")
            .with(
                "source",
                DiagnosticValue::Sensitive(SensitiveKind::DocumentPath, secret.into()),
            )
            .with(
                "caption",
                DiagnosticValue::Sensitive(SensitiveKind::WindowTitle, "Bank statement".into()),
            )
            .with(
                "pointer",
                DiagnosticValue::Sensitive(SensitiveKind::Coordinates, "x=1204".into()),
            )
            .with("frames", DiagnosticValue::Count(3)),
    );

    let preview = report.preview();
    assert!(
        !preview.contains("alice-private") && !preview.contains("family holiday"),
        "{preview}"
    );
    assert!(
        !preview.contains("Bank statement") && !preview.contains("1204"),
        "{preview}"
    );
    assert!(
        preview.contains("<redacted:path>") && preview.contains("frames=3"),
        "{preview}"
    );
    assert!(scan_for_sensitive(&preview).is_empty());
    assert!(scan_for_sensitive(secret).contains(&Finding::Path));

    // Explicit export includes only the path; titles and coordinates stay redacted.
    let export = report.export_with_paths(PathInclusionAck::from_explicit_user_action());
    assert!(export.contains(secret), "{export}");
    assert!(
        !export.contains("Bank statement") && !export.contains("1204"),
        "{export}"
    );

    // The CLI itself: a failing run on a sensitive path never echoes the directory by default.
    let dir = tempfile::Builder::new()
        .prefix("alice-private-")
        .tempdir()
        .unwrap();
    let missing = dir.path().join("family holiday.png");
    let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .arg("convert")
        .arg(&missing)
        .args(["--output", "-"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let leaf = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        !text.contains(&leaf) && !text.contains("family holiday"),
        "{text}"
    );

    receipt(
        "EC-108",
        &sha256(secret.as_bytes()),
        "preview-redacted; export-needs-ack-paths-only; cli-error-has-no-path",
    );
}

/// EC-107 has no executable scenario: the CLI exposes no batch command, so a good-and-bad batch
/// cannot be driven. The test pins that fact so a future batch command must come with the scenario.
#[test]
fn ec_107_batch_command_is_absent_and_not_claimed() {
    let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .arg("--help")
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&output.stdout).to_lowercase();
    assert!(
        !help.contains("batch"),
        "batch now exists: write the EC-107 scenario\n{help}"
    );
}
