//! QA-122: scenario evidence for CLI and diagnostics edge cases EC-106 through EC-110.
//!
//! Hosted by the `asciiwall-cli` crate: `cargo test -p asciiwall-cli --test cli_diagnostics -- --nocapture`.
//! Fixtures are generated from constants in this file or from the shared synthetic font; no
//! third-party media is used. Each scenario prints one `QA-122 receipt` line with the SHA-256 of
//! its fixture bytes so a run can be turned into an evidence record with `scripts/evidence.py`.
//!
//! Scope of this file:
//! - EC-106 and EC-108 run here against the CLI and the shared diagnostics report.
//! - EC-107 runs `asciiwall batch` over good and bad files (procedure `tests/platform/cli_batch.md`).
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

/// A valid RGB PNG of the given size (solid gradient rows).
fn png_image(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let data: Vec<u8> = (0..width * height * 3)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        writer.write_image_data(&data).unwrap();
    }
    bytes
}

/// A PNG whose header claims a huge canvas while the file stays tiny.
fn oversized_png() -> Vec<u8> {
    let mut bytes = png_image(1, 1);
    // IHDR width and height live at byte offsets 16..24; rewrite them and the IHDR CRC.
    bytes[16..20].copy_from_slice(&200_000_u32.to_be_bytes());
    bytes[20..24].copy_from_slice(&200_000_u32.to_be_bytes());
    let mut crc = crc32fast::Hasher::new();
    crc.update(&bytes[12..29]);
    bytes[29..33].copy_from_slice(&crc.finalize().to_be_bytes());
    bytes
}

/// EC-107 (P1): a batch with good and bad files reports one outcome per item, writes outputs
/// only for the good items (no partial file, an existing target of a failed item untouched) and
/// exits with the nonzero aggregate status of the documented batch precedence.
#[test]
fn ec_107_batch_with_good_and_bad_files_reports_per_item_outcomes_and_nonzero_status() {
    use asciiwall_cli::error::{BatchOutcome, ExitCategory, batch_exit};

    let dir = tempfile::tempdir().unwrap();
    let inputs = dir.path().join("inputs");
    let out = dir.path().join("out");
    fs::create_dir_all(&inputs).unwrap();
    fs::create_dir_all(&out).unwrap();
    let font = dir.path().join("font.ttf");
    fs::write(&font, synthetic_font::synthetic_font(false)).unwrap();

    let good_a = png_image(8, 6);
    let good_b = PNG_1X1.to_vec();
    let truncated = good_a[..good_a.len() / 2].to_vec();
    let oversized = oversized_png();
    let fixtures: [(&str, Option<&[u8]>); 5] = [
        ("good-a.png", Some(&good_a)),
        ("truncated.png", Some(&truncated)),
        ("missing.png", None),
        ("oversized.png", Some(&oversized)),
        ("good-b.png", Some(&good_b)),
    ];
    for (name, bytes) in &fixtures {
        if let Some(bytes) = bytes {
            fs::write(inputs.join(name), bytes).unwrap();
        }
    }
    // An existing target for a failing item must survive (outputs publish atomically).
    let protected = out.join("truncated.txt");
    fs::write(&protected, b"previous export, must survive").unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_asciiwall"));
    command.arg("--json").arg("batch");
    for (name, _) in &fixtures {
        command.arg(inputs.join(name));
    }
    let output = command
        .arg("--output-dir")
        .arg(&out)
        .arg("--overwrite")
        .arg("--")
        .arg("--font")
        .arg(&font)
        .args(["--columns", "8", "--charset", " AB"])
        .output()
        .unwrap();
    let status = output.status.code().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let value: serde_json::Value = serde_json::from_str(text.trim()).expect(&text);
    let items = value["result"]["items"].as_array().expect(&text).clone();

    // One outcome per input, in order, each naming only its input's file name.
    assert_eq!(items.len(), fixtures.len(), "{text}");
    for (index, ((name, _), item)) in fixtures.iter().zip(&items).enumerate() {
        assert_eq!(item["index"], index);
        assert_eq!(item["input"], *name);
    }
    assert!(
        !text.contains(&*dir.path().to_string_lossy()),
        "local path leaked: {text}"
    );
    let good: Vec<usize> = vec![0, 4];
    for (index, item) in items.iter().enumerate() {
        if good.contains(&index) {
            assert_eq!(item["status"], "ok", "{item}");
            assert_eq!(item["exit"], 0);
        } else {
            assert_eq!(item["status"], "error", "{item}");
            assert_ne!(item["exit"], 0, "{item}");
            assert!(item["output"].is_null());
        }
    }
    // Good items produced outputs; bad items produced none and replaced nothing.
    let mut produced = only_entry(&out);
    produced.sort();
    assert_eq!(produced, ["good-a.txt", "good-b.txt", "truncated.txt"]);
    assert_eq!(
        fs::read(&protected).unwrap(),
        b"previous export, must survive"
    );
    assert!(!fs::read(out.join("good-a.txt")).unwrap().is_empty());
    assert_eq!(value["result"]["succeeded"], 2);
    assert_eq!(value["result"]["failed"], 3);
    assert_eq!(value["status"], "error");

    // Aggregate status: nonzero and exactly the documented batch precedence of the item exits.
    let failures: Vec<ExitCategory> = items
        .iter()
        .filter_map(|item| {
            let exit = u8::try_from(item["exit"].as_u64().unwrap()).unwrap();
            (exit != 0).then(|| ExitCategory::from_exit_code(exit).unwrap())
        })
        .collect();
    let expected = batch_exit(&BatchOutcome {
        failures,
        ..BatchOutcome::default()
    });
    assert_ne!(status, 0);
    assert_eq!(status, i32::from(expected.exit_code()), "{text}");
    assert_eq!(value["error"]["code"], "batch.items-failed");

    // An all-good batch exits 0.
    let all_good = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .arg("batch")
        .arg(inputs.join("good-a.png"))
        .arg("--output-dir")
        .arg(&out)
        .arg("--overwrite")
        .arg("--")
        .arg("--font")
        .arg(&font)
        .args(["--columns", "8", "--charset", " AB"])
        .output()
        .unwrap();
    assert_eq!(all_good.status.code(), Some(0));

    let codes: Vec<String> = items
        .iter()
        .map(|item| format!("{}={}", item["input"].as_str().unwrap(), item["exit"]))
        .collect();
    receipt(
        "EC-107",
        &sha256(&[good_a.as_slice(), &truncated, &oversized, &good_b].concat()),
        &format!(
            "per-item-outcomes:{};aggregate-exit={status};outputs-only-for-good-items;failed-item-target-preserved;all-good-batch-exit-0",
            codes.join(",")
        ),
    );
}
