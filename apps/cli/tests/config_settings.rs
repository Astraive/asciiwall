//! `--config` reads the shared settings registry read-only and layers saved values under flags.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[allow(dead_code)]
#[path = "../../../crates/ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

// A generated 1x1 RGBA PNG fixture; no third-party image asset is used.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xff, 0xff, 0xff,
    0x7f, 0x00, 0x09, 0xfb, 0x03, 0xfd, 0x2a, 0x86, 0xe3, 0x8a, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

struct Fixture {
    dir: tempfile::TempDir,
    source: PathBuf,
    font: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        // Created beside the test binary's working directory so Windows offline verification sees a
        // local fixed volume rather than a profile redirected elsewhere.
        let cwd = std::env::current_dir().unwrap();
        let dir = tempfile::Builder::new()
            .prefix(".asciiwall-config-test-")
            .tempdir_in(cwd)
            .unwrap();
        let source = dir.path().join("source image.png");
        let font = dir.path().join("font file.ttf");
        fs::write(&source, PNG).unwrap();
        fs::write(&font, synthetic_font::synthetic_font(false)).unwrap();
        Self { dir, source, font }
    }

    fn config(&self, body: &str) -> PathBuf {
        let path = self.dir.path().join("settings file.toml");
        fs::write(&path, body).unwrap();
        path
    }

    /// `convert` to stdout as ANSI, with `extra` flags and an optional `--config`.
    fn convert(&self, config: Option<&Path>, offline: bool, extra: &[&str]) -> Output {
        let mut args: Vec<&OsStr> = Vec::new();
        if offline {
            args.push(OsStr::new("--offline"));
        }
        if let Some(config) = config {
            args.push(OsStr::new("--config"));
            args.push(config.as_os_str());
        }
        args.extend([
            OsStr::new("convert"),
            self.source.as_os_str(),
            OsStr::new("--font"),
            self.font.as_os_str(),
            OsStr::new("--columns"),
            OsStr::new("12"),
            OsStr::new("--charset"),
            OsStr::new(" AB"),
            OsStr::new("--format"),
            OsStr::new("ansi"),
            OsStr::new("--output"),
            OsStr::new("-"),
        ]);
        args.extend(extra.iter().map(OsStr::new));
        run(args)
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

fn assert_ok(output: &Output) {
    assert_eq!(
        code(output),
        0,
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn document(settings: &str) -> String {
    format!("schema_version = 2\nrevision = 4\n[settings]\n{settings}")
}

#[test]
fn empty_config_changes_nothing_and_is_not_rewritten() {
    let fixture = Fixture::new();
    let body = document("");
    let config = fixture.config(&body);
    let plain = fixture.convert(None, false, &[]);
    assert_ok(&plain);
    let with_config = fixture.convert(Some(&config), false, &[]);
    assert_ok(&with_config);
    assert_eq!(with_config.stdout, plain.stdout);
    assert_eq!(fs::read_to_string(&config).unwrap(), body);
    // No migration backup, lock or temp sibling is created by a read-only load.
    let siblings: Vec<_> = fs::read_dir(fixture.dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(siblings.len(), 3, "{siblings:?}");
}

#[test]
fn saved_colors_apply_but_explicit_flags_win() {
    let fixture = Fixture::new();
    let config = fixture.config(&document(
        "\"color.foreground\" = \"#808080ff\"\n\"color.background\" = \"#404040ff\"\n",
    ));
    let saved = fixture.convert(Some(&config), false, &[]);
    assert_ok(&saved);
    let saved = String::from_utf8(saved.stdout).unwrap();
    assert!(saved.starts_with("\x1b[0m\x1b[38;2;128;128;128;48;2;64;64;64m"));

    let overridden = fixture.convert(Some(&config), false, &["--foreground", "#ffffff"]);
    assert_ok(&overridden);
    let overridden = String::from_utf8(overridden.stdout).unwrap();
    assert!(overridden.starts_with("\x1b[0m\x1b[38;2;255;255;255;48;2;64;64;64m"));
}

#[test]
fn saved_matcher_and_color_mode_match_the_explicit_flags_and_flags_override_them() {
    let fixture = Fixture::new();
    let structural_source = fixture.config(&document(
        "\"conversion.matcher\" = \"structural\"\n\"color.mode\" = \"source\"\n",
    ));
    let by_flags = fixture.convert(
        None,
        false,
        &["--matcher", "structural", "--color", "source"],
    );
    assert_ok(&by_flags);
    let by_config = fixture.convert(Some(&structural_source), false, &[]);
    assert_ok(&by_config);
    assert_eq!(by_config.stdout, by_flags.stdout);

    // An explicit flag, even one equal to the built-in default, beats the saved value.
    let back_to_defaults = fixture.convert(
        Some(&structural_source),
        false,
        &["--matcher", "density", "--color", "mono"],
    );
    assert_ok(&back_to_defaults);
    assert_eq!(
        back_to_defaults.stdout,
        fixture.convert(None, false, &[]).stdout
    );
    assert_ne!(by_config.stdout, back_to_defaults.stdout);
}

#[test]
fn saved_color_mode_unsupported_by_convert_needs_an_explicit_flag() {
    let fixture = Fixture::new();
    let config = fixture.config(&document("\"color.mode\" = \"ansi256\"\n"));
    let output = fixture.convert(Some(&config), false, &[]);
    assert_eq!(code(&output), 3);
    assert!(output.stdout.is_empty());
    assert_ok(&fixture.convert(Some(&config), false, &["--color", "mono"]));
}

#[test]
fn translucent_saved_colors_are_rejected_instead_of_silently_dropped() {
    let fixture = Fixture::new();
    let config = fixture.config(&document("\"color.foreground\" = \"#80808080\"\n"));
    let output = fixture.convert(Some(&config), false, &[]);
    assert_eq!(code(&output), 3);
    assert!(output.stdout.is_empty());
}

#[test]
fn missing_invalid_future_unknown_and_oversized_configs_fail_without_output_or_rewrite() {
    let fixture = Fixture::new();
    let missing = fixture.dir.path().join("absent.toml");
    let output = fixture.convert(Some(&missing), false, &[]);
    assert_eq!(code(&output), 2);
    assert!(output.stdout.is_empty());

    let cases: [(&str, String); 5] = [
        ("malformed", "not = [toml".to_owned()),
        (
            "future schema",
            "schema_version = 999\nrevision = 1\n".to_owned(),
        ),
        ("unknown key", document("\"nope.unknown\" = true\n")),
        (
            "bad value",
            document("\"conversion.matcher\" = \"bogus\"\n"),
        ),
        ("oversized", "#".repeat(ascii_config::MAX_CONFIG_BYTES + 1)),
    ];
    for (name, body) in cases {
        let config = fixture.config(&body);
        let output = fixture.convert(Some(&config), false, &[]);
        let expected = if name == "oversized" { 11 } else { 3 };
        assert_eq!(code(&output), expected, "{name}");
        assert!(output.stdout.is_empty(), "{name}");
        assert_eq!(fs::read_to_string(&config).unwrap(), body, "{name}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains(&*config.to_string_lossy()), "{name}");
    }
}

#[test]
fn older_schema_is_read_without_migrating_the_file() {
    let fixture = Fixture::new();
    let body = "schema_version = 1\nrevision = 2\n[settings]\n\"color.foreground\" = \"#808080ff\"\n\"color.background\" = \"#404040ff\"\n";
    let config = fixture.config(body);
    let output = fixture.convert(Some(&config), false, &[]);
    assert_ok(&output);
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("38;2;128;128;128")
    );
    assert_eq!(fs::read_to_string(&config).unwrap(), body);
}

#[test]
fn directory_as_config_is_a_validation_error() {
    let fixture = Fixture::new();
    let output = fixture.convert(Some(fixture.dir.path()), false, &[]);
    assert_eq!(code(&output), 3);
    assert!(output.stdout.is_empty());
}

#[test]
fn json_status_reports_config_failures_with_stable_codes() {
    let fixture = Fixture::new();
    let config = fixture.config("not = [toml");
    let output = run([
        OsStr::new("--json"),
        OsStr::new("--config"),
        config.as_os_str(),
        OsStr::new("convert"),
        fixture.source.as_os_str(),
        OsStr::new("--font"),
        fixture.font.as_os_str(),
        OsStr::new("--output"),
        fixture.dir.path().join("out.txt").as_os_str(),
    ]);
    assert_eq!(code(&output), 3);
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["command"], "convert");
    assert_eq!(body["error"]["code"], "cli.validation");
    assert!(!fixture.dir.path().join("out.txt").exists());
}

#[test]
fn other_commands_still_fail_closed_on_config() {
    let fixture = Fixture::new();
    let config = fixture.config(&document(""));
    let output = run([
        OsStr::new("--config"),
        config.as_os_str(),
        OsStr::new("preview"),
        fixture.source.as_os_str(),
    ]);
    assert_eq!(code(&output), 4);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("only supported by convert"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(windows)]
mod offline {
    use super::*;

    const REMOTE_SOURCE: &str = r"\\offline.invalid\share\source.png";

    fn convert_remote(fixture: &Fixture, config: Option<&Path>, offline: bool) -> Output {
        let mut args: Vec<&OsStr> = Vec::new();
        if offline {
            args.push(OsStr::new("--offline"));
        }
        if let Some(config) = config {
            args.push(OsStr::new("--config"));
            args.push(config.as_os_str());
        }
        args.extend([
            OsStr::new("convert"),
            OsStr::new(REMOTE_SOURCE),
            OsStr::new("--font"),
            fixture.font.as_os_str(),
            OsStr::new("--output"),
            OsStr::new("-"),
            OsStr::new("--format"),
            OsStr::new("txt"),
        ]);
        run(args)
    }

    fn rejected_offline(output: &Output) -> bool {
        code(output) == 2
            && String::from_utf8_lossy(&output.stderr)
                .contains("offline path checks reject known remote")
    }

    #[test]
    fn offline_flag_reads_local_config_through_the_pinned_handle() {
        let fixture = Fixture::new();
        let config = fixture.config(&document(
            "\"color.foreground\" = \"#808080ff\"\n\"color.background\" = \"#404040ff\"\n",
        ));
        let output = fixture.convert(Some(&config), true, &[]);
        assert_ok(&output);
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("38;2;128;128;128")
        );
    }

    #[test]
    fn offline_flag_rejects_a_remote_or_missing_config() {
        let fixture = Fixture::new();
        let remote = Path::new(r"\\offline.invalid\share\settings.toml");
        let output = fixture.convert(Some(remote), true, &[]);
        assert!(rejected_offline(&output), "{output:?}");
        let missing = fixture.dir.path().join("absent.toml");
        let output = fixture.convert(Some(&missing), true, &[]);
        assert_eq!(code(&output), 2);
        assert!(output.stdout.is_empty());
    }

    #[test]
    fn saved_disabled_network_preference_applies_offline_path_checks() {
        let fixture = Fixture::new();
        let config = fixture.config(&document("\"privacy.network-enabled\" = false\n"));
        let output = convert_remote(&fixture, Some(&config), false);
        assert!(rejected_offline(&output), "{output:?}");
    }

    #[test]
    fn offline_flag_overrides_a_saved_enabled_network_preference() {
        let fixture = Fixture::new();
        let config = fixture.config(&document("\"privacy.network-enabled\" = true\n"));
        let output = convert_remote(&fixture, Some(&config), true);
        assert!(rejected_offline(&output), "{output:?}");
        // Without the flag the saved "enabled" preference applies no offline verification, so
        // the remote path is attempted normally and fails as an ordinary I/O error instead.
        let output = convert_remote(&fixture, Some(&config), false);
        assert!(!rejected_offline(&output), "{output:?}");
    }

    #[test]
    fn absent_network_preference_is_not_a_saved_preference() {
        let fixture = Fixture::new();
        let config = fixture.config(&document(""));
        let output = convert_remote(&fixture, Some(&config), false);
        assert!(!rejected_offline(&output), "{output:?}");
    }
}
