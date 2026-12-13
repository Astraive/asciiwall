use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use ascii_core::CancellationToken;

#[allow(dead_code)]
#[path = "../../../crates/ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

fn solid_rgba_png(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![64u8; usize::try_from(width * height).unwrap() * 4];
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&pixels).unwrap();
    drop(writer);
    encoded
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
    output.status.code().unwrap()
}

fn json(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).expect("stdout is one JSON object")
}

fn args<'a>(parts: &'a [&'a str], paths: &'a [&'a Path]) -> Vec<&'a OsStr> {
    let mut all: Vec<&OsStr> = parts.iter().map(OsStr::new).collect();
    all.extend(paths.iter().map(|path| path.as_os_str()));
    all
}

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("source.png"), solid_rgba_png(64, 48)).unwrap();
        fs::write(
            dir.path().join("font.ttf"),
            synthetic_font::default_repertoire_font(),
        )
        .unwrap();
        Self { dir }
    }
    fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }
}

#[test]
fn bake_with_fixed_seed_reports_identical_recipe_twice() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let output_path = fixture.path("wave.ascii-clip");
    let mut recipes = Vec::new();
    for _ in 0..2 {
        let output = run([
            "--json",
            "bake",
            source.to_str().unwrap(),
            "--output",
            output_path.to_str().unwrap(),
            "--fps",
            "30000/1001",
            "--duration",
            "2s",
            "--seed",
            "42",
            "--width",
            "120",
            "--event-replay",
            "recorded",
        ]);
        assert_eq!(code(&output), 4);
        let response = json(&output);
        assert_eq!(response["command"], "bake");
        assert_eq!(response["error"]["category"], "capability");
        recipes.push(response["result"]["recipe"].clone());
    }
    assert_eq!(recipes[0], recipes[1]);
    let recipe = &recipes[0];
    assert_eq!(recipe["seed"], 42);
    assert_eq!(recipe["seed_defaulted"], false);
    assert_eq!(recipe["fps"]["numerator"], 30000);
    assert_eq!(recipe["fps"]["denominator"], 1001);
    assert_eq!(recipe["frames"], 59);
    assert_eq!(recipe["event_replay"], "recorded");
    assert_eq!(recipe["audio"], "absent");
    assert!(
        recipe["warnings"][0]
            .as_str()
            .unwrap()
            .contains("interaction is not retained")
    );
    assert!(!output_path.exists());
}

#[test]
fn unsupported_encoder_lists_the_actual_inventory() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let destination = fixture.path("rain.webm");
    let output = run([
        "--json",
        "bake",
        source.to_str().unwrap(),
        "--output",
        destination.to_str().unwrap(),
        "--duration",
        "1s",
        "--encoder",
        "h264",
    ]);
    assert_eq!(code(&output), 4);
    let response = json(&output);
    assert_eq!(response["error"]["code"], "cli.capability-unavailable");
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("supported encoders: none")
    );
    assert_eq!(
        response["result"]["supported_encoders"],
        serde_json::json!([])
    );
    assert_eq!(response["result"]["recipe"]["audio"], "absent");
    assert!(!destination.exists());
}

#[test]
fn cancelled_bake_preserves_the_original_and_leaves_no_staging() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let destination = fixture.path("existing.ascii-clip");
    fs::write(&destination, b"original").unwrap();
    let cancellation = Arc::new(CancellationToken::new());
    cancellation.cancel();
    let arguments = [
        "asciiwall",
        "bake",
        source.to_str().unwrap(),
        "--output",
        destination.to_str().unwrap(),
        "--duration",
        "1s",
        "--overwrite",
    ];
    let status = asciiwall_cli::run_with_cancellation(
        arguments.iter().map(std::ffi::OsString::from),
        &cancellation,
    );
    assert_eq!(
        format!("{status:?}"),
        format!("{:?}", std::process::ExitCode::from(10))
    );
    assert_eq!(fs::read(&destination).unwrap(), b"original");
    let entries: Vec<_> = fs::read_dir(fixture.dir.path()).unwrap().collect();
    assert_eq!(entries.len(), 3, "no staging files: {entries:?}");
}

#[test]
fn bake_usage_errors_do_not_touch_the_destination() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let destination = fixture.path("existing.ascii-clip");
    fs::write(&destination, b"original").unwrap();
    let base = |extra: &[&str]| {
        let mut command = vec![
            "bake",
            source.to_str().unwrap(),
            "--output",
            destination.to_str().unwrap(),
        ];
        command.extend_from_slice(extra);
        run(command)
    };
    // Existing output without --overwrite.
    assert_eq!(code(&base(&["--duration", "1s"])), 2);
    // Format conflicts with the extension.
    assert_eq!(
        code(&base(&[
            "--duration",
            "1s",
            "--format",
            "video",
            "--overwrite"
        ])),
        2
    );
    // Encoder only applies to video.
    assert_eq!(
        code(&base(&[
            "--duration",
            "1s",
            "--encoder",
            "x",
            "--overwrite"
        ])),
        2
    );
    // Malformed rate and a range shorter than one frame.
    assert_eq!(
        code(&base(&["--duration", "1s", "--fps", "0", "--overwrite"])),
        2
    );
    assert_eq!(
        code(&base(&["--duration", "10ms", "--fps", "30", "--overwrite"])),
        2
    );
    assert_eq!(fs::read(&destination).unwrap(), b"original");
}

#[test]
fn preview_safe_mode_stays_an_ordinary_window_without_desktop_host() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let output = run(args(
        &["--json", "preview", "--safe-mode", "--columns", "80"],
        &[&source],
    ));
    assert_eq!(code(&output), 4);
    let response = json(&output);
    assert_eq!(response["command"], "preview");
    assert_eq!(response["result"]["window"], "ordinary");
    assert_eq!(response["result"]["desktop_host"], false);
    assert_eq!(response["result"]["safe_mode"], true);
    assert_eq!(response["result"]["columns"], 80);
    assert!(
        !response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("wallpaper is")
    );

    let missing = run(["preview", fixture.path("missing.png").to_str().unwrap()]);
    assert_ne!(code(&missing), 0);
}

#[test]
fn benchmark_requires_explicit_counts_and_writes_evidence() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let font = fixture.path("font.ttf");
    let evidence = fixture.path("evidence.json");

    // Warmup and frames have no implicit defaults.
    assert_eq!(code(&run(args(&["benchmark"], &[&source]))), 2);
    assert_eq!(
        code(&run(args(
            &["benchmark", "--frames", "2", "--output"],
            &[&evidence]
        ))),
        2
    );
    // Neither evidence destination nor JSON requested.
    let output = run(args(
        &["benchmark", "--warmup", "1", "--frames", "2", "--font"],
        &[&font],
    ));
    assert_eq!(code(&output), 2);

    let output = run([
        OsStr::new("benchmark"),
        source.as_os_str(),
        OsStr::new("--warmup"),
        OsStr::new("1"),
        OsStr::new("--frames"),
        OsStr::new("3"),
        OsStr::new("--columns"),
        OsStr::new("40"),
        OsStr::new("--font"),
        font.as_os_str(),
        OsStr::new("--output"),
        evidence.as_os_str(),
    ]);
    assert_eq!(
        code(&output),
        0,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&fs::read(&evidence).unwrap()).unwrap();
    assert_eq!(report["requested"]["warmup"], 1);
    assert_eq!(report["requested"]["frames"], 3);
    assert_eq!(report["samples_ns"].as_array().unwrap().len(), 3);
    assert_eq!(report["grid"]["columns"], 40);
    assert_eq!(report["claims"], "none");
    assert_eq!(report["gpu_used"], false);
    assert!(report.get("baseline").is_none() && report.get("verdict").is_none());

    // The evidence file is not replaced without --overwrite.
    let again = run([
        OsStr::new("benchmark"),
        source.as_os_str(),
        OsStr::new("--warmup"),
        OsStr::new("0"),
        OsStr::new("--frames"),
        OsStr::new("1"),
        OsStr::new("--font"),
        font.as_os_str(),
        OsStr::new("--output"),
        evidence.as_os_str(),
    ]);
    assert_eq!(code(&again), 2);
}

#[test]
fn benchmark_json_mode_prints_evidence_on_stdout() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let font = fixture.path("font.ttf");
    let output = run([
        OsStr::new("--json"),
        OsStr::new("benchmark"),
        source.as_os_str(),
        OsStr::new("--warmup"),
        OsStr::new("0"),
        OsStr::new("--frames"),
        OsStr::new("2"),
        OsStr::new("--font"),
        font.as_os_str(),
    ]);
    assert_eq!(
        code(&output),
        0,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response = json(&output);
    assert_eq!(response["command"], "benchmark");
    assert_eq!(
        response["evidence"]["samples_ns"].as_array().unwrap().len(),
        2
    );
}

#[test]
fn new_commands_fail_closed_on_offline_and_config() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    for flags in [["--offline"], ["--config"]] {
        let mut command: Vec<&OsStr> = flags.iter().map(OsStr::new).collect();
        let config = fixture.path("config.toml");
        if flags[0] == "--config" {
            command.push(config.as_os_str());
        }
        command.extend([OsStr::new("preview"), source.as_os_str()]);
        assert_eq!(code(&run(command)), 4);
    }
}
