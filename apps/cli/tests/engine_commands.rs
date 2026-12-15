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

/// Two-frame animated GIF source at 2 fps: black for 500 ms, then white, looping.
fn two_frame_gif() -> Vec<u8> {
    use ascii_media::{
        EncodeFrame, ExportFrameRate, FrameEncoder, GifFrameEncoder, GifMuxer, ReceiveOutcome,
        VideoPixelFormat,
    };
    let (width, height) = (64, 48);
    let rate = ExportFrameRate::new(2, 1).unwrap();
    let mut muxer = GifMuxer::new(Vec::new(), width, height, 2).unwrap();
    let mut encoder = GifFrameEncoder::new(width, height, rate).unwrap();
    for (pts, value) in [(0_u64, 0_u8), (1, 255)] {
        encoder
            .send_frame(EncodeFrame {
                pts,
                duration: 1,
                width,
                height,
                format: VideoPixelFormat::Rgb8,
                data: vec![value; (width * height * 3) as usize],
            })
            .unwrap();
        while let ReceiveOutcome::Packet(packet) = encoder.receive_packet().unwrap() {
            muxer.write_packet(&packet).unwrap();
        }
    }
    muxer.finish().unwrap();
    std::mem::take(muxer.get_mut())
}

fn bake(fixture: &Fixture, source: &Path, output: &Path, extra: &[&str]) -> Output {
    let font = fixture.path("font.ttf");
    let mut command: Vec<&OsStr> = vec![
        OsStr::new("--json"),
        OsStr::new("bake"),
        source.as_os_str(),
        OsStr::new("--output"),
        output.as_os_str(),
        OsStr::new("--font"),
        font.as_os_str(),
    ];
    command.extend(extra.iter().map(OsStr::new));
    run(command)
}

fn assert_ok(output: &Output) -> serde_json::Value {
    assert_eq!(
        code(output),
        0,
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    json(output)
}

#[test]
fn bake_with_fixed_seed_writes_identical_clips_twice() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let mut responses = Vec::new();
    for name in ["a.ascii-clip", "b.ascii-clip"] {
        let output = bake(
            &fixture,
            &source,
            &fixture.path(name),
            &[
                "--fps",
                "30000/1001",
                "--duration",
                "2s",
                "--seed",
                "42",
                "--width",
                "40",
            ],
        );
        responses.push(assert_ok(&output));
    }
    let first = fs::read(fixture.path("a.ascii-clip")).unwrap();
    assert_eq!(first, fs::read(fixture.path("b.ascii-clip")).unwrap());
    let result = &responses[0]["result"];
    assert_eq!(responses[0]["command"], "bake");
    assert_eq!(result["recipe"], responses[1]["result"]["recipe"]);
    let recipe = &result["recipe"];
    assert_eq!(recipe["seed"], 42);
    assert_eq!(recipe["seed_defaulted"], false);
    assert_eq!(recipe["fps"]["numerator"], 30000);
    assert_eq!(recipe["fps"]["denominator"], 1001);
    assert_eq!(recipe["frames"], 59);
    assert_eq!(recipe["event_replay"], "none");
    assert_eq!(recipe["audio"], "absent");
    assert!(
        recipe["warnings"][0]
            .as_str()
            .unwrap()
            .contains("interaction is not retained")
    );
    let receipt = &result["receipt"];
    assert_eq!(receipt["outcome"], "committed");
    assert_eq!(receipt["target"], "ascii-clip");
    assert_eq!(receipt["validation"]["reader"], "ascii-clip reader");
    assert_eq!(receipt["output_bytes"], first.len());
    assert_eq!(
        receipt["output_digest_sha256"],
        responses[1]["result"]["receipt"]["output_digest_sha256"]
    );
    assert_eq!(result["grid"]["columns"], 40);

    let clip = ascii_media::parse_ascii_clip(&first).unwrap();
    assert_eq!(clip.frames().len(), 59);
    assert_eq!(clip.columns(), 40);
    assert_eq!(
        u64::from(clip.rows()),
        result["grid"]["rows"].as_u64().unwrap()
    );
    let mut glyphs = clip.glyphs().to_vec();
    glyphs.sort_unstable();
    let mut repertoire: Vec<char> = " .:-=+*#%@".chars().collect();
    repertoire.sort_unstable();
    assert_eq!(glyphs, repertoire, "the clip carries the bake repertoire");
    // Frame k starts at k * 1001/30000 s, rounded to microseconds.
    assert_eq!(clip.frames()[30].pts_us(), 1_001_000);
}

#[test]
fn bake_samples_animated_sources_on_the_recipe_timeline() {
    let fixture = Fixture::new();
    let source = fixture.path("blink.gif");
    fs::write(&source, two_frame_gif()).unwrap();
    let destination = fixture.path("blink.ascii-clip");
    let output = bake(
        &fixture,
        &source,
        &destination,
        &[
            "--fps",
            "4",
            "--start",
            "250ms",
            "--duration",
            "2s",
            "--width",
            "8",
        ],
    );
    assert_ok(&output);
    let clip = ascii_media::parse_ascii_clip(&fs::read(&destination).unwrap()).unwrap();
    assert_eq!(clip.frames().len(), 8);
    // Frame times 250, 500, 750, ... ms over a 1 s loop: black, white, white, black, ...
    let glyph = |index: usize| clip.frames()[index].cells()[0].glyph_index();
    let shown: Vec<bool> = (0..8).map(|index| glyph(index) == glyph(0)).collect();
    assert_eq!(
        shown,
        [true, false, false, true, true, false, false, true],
        "source frame chosen per recipe time"
    );
}

#[test]
fn bake_video_writes_gif_and_apng_that_reopen() {
    let fixture = Fixture::new();
    let source = fixture.path("blink.gif");
    fs::write(&source, two_frame_gif()).unwrap();
    let limits = ascii_media::DecodeLimits::new(
        ascii_core::Budget::new(1 << 24, 1 << 26, 1 << 26),
        ascii_media::DecodeResources::new(1, 1 << 28),
        4096,
        4096,
        1 << 26,
        1 << 24,
    );
    for (name, extra, reader) in [
        ("out.gif", &[][..], "gif 0.14.0 decoder"),
        ("out.apng", &[][..], "png 0.18.0 APNG decoder"),
        (
            "out.png",
            &["--format", "video", "--encoder", "apng"][..],
            "png 0.18.0 APNG decoder",
        ),
    ] {
        let destination = fixture.path(name);
        let mut arguments = vec![
            "--fps",
            "4",
            "--duration",
            "1s",
            "--width",
            "96",
            "--height",
            "60",
        ];
        arguments.extend_from_slice(extra);
        let response = assert_ok(&bake(&fixture, &source, &destination, &arguments));
        let receipt = &response["result"]["receipt"];
        assert_eq!(receipt["target"], "video", "{name}");
        assert_eq!(receipt["validation"]["reader"], reader, "{name}");
        assert!(receipt["backend"].as_str().unwrap().contains("no FFmpeg"));
        let bytes = fs::read(&destination).unwrap();
        let animation = ascii_media::decode_animation(
            &mut std::io::Cursor::new(&bytes),
            &limits,
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(animation.frames().len(), 4, "{name}");
        for frame in animation.frames() {
            let image = frame.image();
            assert_eq!((image.width(), image.height()), (96, 60), "{name}");
            assert_eq!(frame.duration().as_millis(), 250, "{name}");
        }
        // 96 px / 8 px cells = 12 columns.
        assert_eq!(response["result"]["grid"]["columns"], 12);
    }
}

#[test]
fn unsupported_encoders_and_rates_list_the_actual_inventory() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let cases: [(&str, &[&str], &str); 4] = [
        (
            "rain.webm",
            &["--encoder", "h264"],
            "video encoder \"h264\" is not included",
        ),
        ("rain.webm", &[], "writes .webm output"),
        (
            "rain.mp4",
            &["--encoder", "gif"],
            "cannot write .mp4 output",
        ),
        ("fast.gif", &["--fps", "60"], "use at most 50 fps"),
    ];
    for (name, extra, message) in cases {
        let destination = fixture.path(name);
        let mut arguments = vec!["--duration", "1s"];
        arguments.extend_from_slice(extra);
        let output = bake(&fixture, &source, &destination, &arguments);
        assert_eq!(code(&output), 4, "{name} {extra:?}");
        let response = json(&output);
        assert_eq!(response["error"]["code"], "cli.capability-unavailable");
        let text = response["error"]["message"].as_str().unwrap();
        assert!(text.contains(message), "{text}");
        assert_eq!(
            response["result"]["supported_encoders"],
            serde_json::json!(["gif", "apng"])
        );
        assert_eq!(response["result"]["recipe"]["audio"], "absent");
        assert!(!destination.exists());
    }
    // Replay of recorded events and a missing font are explicit capability errors too.
    let destination = fixture.path("clip.ascii-clip");
    let replay = bake(
        &fixture,
        &source,
        &destination,
        &["--duration", "1s", "--event-replay", "recorded"],
    );
    assert_eq!(code(&replay), 4);
    let no_font = run(args(
        &["bake", "--duration", "1s", "--output"],
        &[&destination, &source],
    ));
    assert_eq!(code(&no_font), 4);
    assert!(!destination.exists());
}

#[test]
fn bake_overwrite_replaces_only_after_success() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let destination = fixture.path("existing.gif");
    fs::write(&destination, b"original").unwrap();
    // Unsupported rate: fails before rendering, original kept.
    let failed = bake(
        &fixture,
        &source,
        &destination,
        &["--duration", "1s", "--fps", "120", "--overwrite"],
    );
    assert_eq!(code(&failed), 4);
    assert_eq!(fs::read(&destination).unwrap(), b"original");
    let replaced = assert_ok(&bake(
        &fixture,
        &source,
        &destination,
        &[
            "--duration",
            "500ms",
            "--fps",
            "10",
            "--width",
            "64",
            "--overwrite",
        ],
    ));
    assert_eq!(replaced["result"]["receipt"]["replaced_existing"], true);
    assert!(fs::read(&destination).unwrap().starts_with(b"GIF89a"));
    let entries: Vec<_> = fs::read_dir(fixture.dir.path()).unwrap().collect();
    assert_eq!(entries.len(), 3, "no staging files: {entries:?}");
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

/// Writes `presets.toml` into `<root>/config`, the store `--data-root <root>` reads.
fn write_presets(root: &Path, text: &str) -> std::path::PathBuf {
    let config = root.join("config");
    fs::create_dir_all(&config).unwrap();
    let path = config.join("presets.toml");
    fs::write(&path, text).unwrap();
    path
}

const PRESETS: &str = r#"schema_version = 1
[[preset]]
id = "base"
name = "Base"
version = 1
[preset.portable]
"grid.columns" = 48
"conversion.gamma" = 1.25
[[preset]]
id = "coarse"
name = "Coarse"
version = 2
parent = "base"
[preset.portable]
"charset.mode" = "custom"
"charset.custom" = " .#"
"#;

fn benchmark_json(fixture: &Fixture, root: &Path, extra: &[&str]) -> Output {
    let source = fixture.path("source.png");
    let font = fixture.path("font.ttf");
    let mut command: Vec<&OsStr> = vec![
        OsStr::new("--json"),
        OsStr::new("--data-root"),
        root.as_os_str(),
        OsStr::new("benchmark"),
        source.as_os_str(),
        OsStr::new("--warmup"),
        OsStr::new("0"),
        OsStr::new("--frames"),
        OsStr::new("1"),
        OsStr::new("--font"),
        font.as_os_str(),
    ];
    command.extend(extra.iter().map(OsStr::new));
    run(command)
}

#[test]
fn benchmark_and_preview_apply_presets_from_the_shared_store() {
    let fixture = Fixture::new();
    let root = fixture.path("root");
    let store = write_presets(&root, PRESETS);

    // The inherited grid.columns and the custom repertoire apply; the rest is reported.
    let response = assert_ok(&benchmark_json(&fixture, &root, &["--preset", "coarse"]));
    let requested = &response["evidence"]["requested"];
    assert_eq!(requested["columns"], 48);
    assert_eq!(requested["preset"]["id"], "coarse");
    assert_eq!(requested["preset"]["version"], 2);
    assert_eq!(requested["preset"]["repertoire_glyphs"], 3);
    assert_eq!(
        requested["preset"]["ignored"],
        serde_json::json!(["conversion.gamma"])
    );
    assert_eq!(response["evidence"]["grid"]["columns"], 48);

    // An explicit --columns wins over the preset.
    let response = assert_ok(&benchmark_json(
        &fixture,
        &root,
        &["--preset", "coarse", "--columns", "40"],
    ));
    assert_eq!(response["evidence"]["grid"]["columns"], 40);

    // An unknown preset is a validation error that lists the saved presets.
    let output = benchmark_json(&fixture, &root, &["--preset", "missing"]);
    assert_eq!(code(&output), 3);
    let response = json(&output);
    assert_eq!(response["error"]["code"], "cli.preset-unknown");
    assert_eq!(
        response["result"]["available_presets"],
        serde_json::json!(["base", "coarse"])
    );

    // Preview resolves the same preset before it needs a font or a window.
    let source = fixture.path("source.png");
    let output = run([
        OsStr::new("--json"),
        OsStr::new("--data-root"),
        root.as_os_str(),
        OsStr::new("preview"),
        source.as_os_str(),
        OsStr::new("--safe-mode"),
        OsStr::new("--preset"),
        OsStr::new("coarse"),
    ]);
    assert_eq!(code(&output), 4);
    let response = json(&output);
    assert_eq!(response["result"]["columns"], 48);
    assert_eq!(response["result"]["preset"]["id"], "coarse");
    assert_eq!(response["result"]["window"], "ordinary");
    assert_eq!(response["result"]["desktop_host"], false);

    // A preset file the registry rejects fails closed and is left byte-for-byte unchanged.
    let invalid = PRESETS.replace("\"grid.columns\" = 48", "\"grid.columns\" = 5000");
    fs::write(&store, &invalid).unwrap();
    let output = benchmark_json(&fixture, &root, &["--preset", "coarse"]);
    assert_eq!(code(&output), 3);
    assert_eq!(json(&output)["error"]["code"], "preset.invalid_value");
    assert_eq!(fs::read_to_string(&store).unwrap(), invalid);
}

#[test]
fn new_commands_fail_closed_on_offline_and_config() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let font = fixture.path("font.ttf");
    let config = fixture.path("config.toml");
    fs::write(&config, "schema_version = 1\n").unwrap();
    // Existing outputs must stay byte-for-byte unchanged even with --overwrite, and a valid
    // preset store must not be consulted once a global is refused.
    let clip = fixture.path("existing.ascii-clip");
    fs::write(&clip, b"original clip").unwrap();
    let evidence = fixture.path("existing-evidence.json");
    fs::write(&evidence, b"original evidence").unwrap();
    let root = fixture.path("root");
    write_presets(&root, PRESETS);

    let globals = [
        (vec![OsStr::new("--offline")], "--offline"),
        (vec![OsStr::new("--config"), config.as_os_str()], "--config"),
    ];
    for (global, flag) in &globals {
        let commands: [(&str, Vec<&OsStr>); 3] = [
            (
                "preview",
                vec![
                    OsStr::new("preview"),
                    source.as_os_str(),
                    OsStr::new("--font"),
                    font.as_os_str(),
                    OsStr::new("--preset"),
                    OsStr::new("coarse"),
                ],
            ),
            (
                "bake",
                vec![
                    OsStr::new("bake"),
                    source.as_os_str(),
                    OsStr::new("--output"),
                    clip.as_os_str(),
                    OsStr::new("--overwrite"),
                    OsStr::new("--duration"),
                    OsStr::new("1s"),
                    OsStr::new("--font"),
                    font.as_os_str(),
                ],
            ),
            (
                "benchmark",
                vec![
                    OsStr::new("benchmark"),
                    source.as_os_str(),
                    OsStr::new("--warmup"),
                    OsStr::new("0"),
                    OsStr::new("--frames"),
                    OsStr::new("1"),
                    OsStr::new("--font"),
                    font.as_os_str(),
                    OsStr::new("--preset"),
                    OsStr::new("coarse"),
                    OsStr::new("--output"),
                    evidence.as_os_str(),
                    OsStr::new("--overwrite"),
                ],
            ),
        ];
        for (name, tail) in commands {
            let mut command = vec![
                OsStr::new("--json"),
                OsStr::new("--data-root"),
                root.as_os_str(),
            ];
            command.extend(global.iter().copied());
            command.extend(tail);
            let output = run(command);
            assert_eq!(code(&output), 4, "{flag} {name}");
            let response = json(&output);
            assert_eq!(
                response["error"]["code"], "cli.capability-unavailable",
                "{flag} {name}"
            );
            let message = response["error"]["message"].as_str().unwrap();
            assert!(message.contains(flag.trim_start_matches('-')), "{message}");
            assert!(output.stderr.is_empty(), "{flag} {name}");
        }
    }
    assert_eq!(fs::read(&clip).unwrap(), b"original clip");
    assert_eq!(fs::read(&evidence).unwrap(), b"original evidence");
    // No staging file was left beside either output.
    let mut leftovers: Vec<String> = fs::read_dir(fixture.path(""))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    leftovers.sort();
    assert!(
        leftovers
            .iter()
            .all(|name| !name.contains(".tmp") && !name.contains("staging")),
        "{leftovers:?}"
    );
}

#[cfg(windows)]
mod preview_window {
    use std::ffi::c_void;
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use ascii_core::CancellationToken;

    use super::{Fixture, two_frame_gif};

    type Hwnd = *mut c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn FindWindowExW(parent: Hwnd, after: Hwnd, class: *const u16, title: *const u16) -> Hwnd;
        fn GetWindowThreadProcessId(hwnd: Hwnd, process: *mut u32) -> u32;
        fn GetParent(hwnd: Hwnd) -> Hwnd;
        fn GetWindow(hwnd: Hwnd, command: u32) -> Hwnd;
        fn GetWindowLongW(hwnd: Hwnd, index: i32) -> i32;
        fn IsWindowVisible(hwnd: Hwnd) -> i32;
        fn PostMessageW(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> i32;
    }

    const GW_OWNER: u32 = 4;
    const GWL_STYLE: i32 = -16;
    const WS_CHILD: u32 = 0x4000_0000;
    const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
    const WM_CLOSE: u32 = 0x0010;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// This process's preview window, if one exists. Other processes (parallel test runs)
    /// may own windows of the same class; they are skipped, never touched.
    fn own_preview_window() -> Option<Hwnd> {
        let class = wide("AsciiwallCliPreview");
        let mut after: Hwnd = std::ptr::null_mut();
        loop {
            // SAFETY: `class` is a NUL-terminated UTF-16 string; a null title matches any.
            let hwnd = unsafe {
                FindWindowExW(
                    std::ptr::null_mut(),
                    after,
                    class.as_ptr(),
                    std::ptr::null(),
                )
            };
            if hwnd.is_null() {
                return None;
            }
            let mut process = 0_u32;
            // SAFETY: Read-only query; `process` is a valid out pointer.
            unsafe { GetWindowThreadProcessId(hwnd, &mut process) };
            if process == std::process::id() {
                return Some(hwnd);
            }
            after = hwnd;
        }
    }

    /// Waits for the preview window to be shown, checks it is an ordinary top-level window,
    /// then returns it.
    ///
    /// The window exists (and `FindWindowExW` can see it) between `CreateWindowExW` and
    /// `ShowWindow`, so an invisible window means "not opened yet", not a failure.
    fn ordinary_window() -> usize {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            // SAFETY: Read-only query on a window handle.
            if let Some(hwnd) = own_preview_window().filter(|&h| unsafe { IsWindowVisible(h) } != 0)
            {
                // SAFETY: Read-only queries on a window handle.
                unsafe {
                    assert!(GetParent(hwnd).is_null(), "no parent window");
                    assert!(GetWindow(hwnd, GW_OWNER).is_null(), "no owner window");
                    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
                    assert_eq!(style & WS_CHILD, 0, "not a child window");
                    assert_eq!(style & WS_OVERLAPPEDWINDOW, WS_OVERLAPPEDWINDOW);
                }
                return hwnd as usize;
            }
            assert!(Instant::now() < deadline, "preview window did not open");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Cancels the preview when dropped, so a failing assertion closes the window instead of
    /// leaving it open (the in-process run holds the stdout lock until the window closes, which
    /// would otherwise block the test harness forever).
    struct CancelOnDrop(Arc<CancellationToken>);

    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }

    fn start(
        arguments: Vec<std::ffi::OsString>,
        token: Arc<CancellationToken>,
    ) -> std::thread::JoinHandle<ExitCode> {
        std::thread::spawn(move || asciiwall_cli::run_with_cancellation(arguments, &token))
    }

    /// One test drives both exits so two preview windows never exist at once.
    #[test]
    fn preview_opens_an_ordinary_window_closed_by_user_or_cancellation() {
        let fixture = Fixture::new();
        let source = fixture.path("blink.gif");
        std::fs::write(&source, two_frame_gif()).unwrap();
        let font = fixture.path("font.ttf");
        let arguments = |extra: &[&str]| {
            let mut all: Vec<std::ffi::OsString> = vec![
                "asciiwall".into(),
                "--quiet".into(),
                "preview".into(),
                source.clone().into(),
                "--font".into(),
                font.clone().into(),
                "--columns".into(),
                "16".into(),
            ];
            all.extend(extra.iter().map(Into::into));
            all
        };

        // Closed by the user (WM_CLOSE, as from the title bar): success.
        let token = Arc::new(CancellationToken::new());
        let guard = CancelOnDrop(Arc::clone(&token));
        let handle = start(arguments(&[]), Arc::clone(&token));
        let hwnd = ordinary_window();
        // Let the animation timer run at least one frame.
        std::thread::sleep(Duration::from_millis(600));
        // SAFETY: Posting a close request to a live top-level window.
        assert_ne!(unsafe { PostMessageW(hwnd as Hwnd, WM_CLOSE, 0, 0) }, 0);
        let status = handle.join().unwrap();
        // The run has already returned, so cancelling now cannot change its status.
        drop(guard);
        assert_eq!(format!("{status:?}"), format!("{:?}", ExitCode::SUCCESS));

        // Safe mode, closed by cancellation (Ctrl+C): the window closes, exit 10.
        let token = Arc::new(CancellationToken::new());
        let _guard = CancelOnDrop(Arc::clone(&token));
        let handle = start(arguments(&["--safe-mode"]), Arc::clone(&token));
        ordinary_window();
        token.cancel();
        let status = handle.join().unwrap();
        assert_eq!(format!("{status:?}"), format!("{:?}", ExitCode::from(10)));
        assert!(own_preview_window().is_none());
    }
}

const PACKAGE_ID: &str = "org.example.baked-rain";

/// Writes a package descriptor and its license file next to each other.
fn package_descriptor(fixture: &Fixture, extra: serde_json::Value) -> std::path::PathBuf {
    fs::create_dir_all(fixture.path("pkg/licenses")).unwrap();
    fs::write(fixture.path("pkg/licenses/cc0.txt"), "CC0 1.0 Universal\n").unwrap();
    let mut descriptor = serde_json::json!({
        "id": PACKAGE_ID,
        "version": "1.0.0",
        "name": "Baked Rain",
        "summary": "A baked ASCII clip.",
        "authors": [{ "name": "Fixture Author" }],
        "license": "CC0-1.0",
        "license_files": ["licenses/cc0.txt"],
        "tags": ["baked"]
    });
    for (key, value) in extra.as_object().unwrap() {
        descriptor[key] = value.clone();
    }
    let path = fixture.path("pkg/package.json");
    fs::write(&path, serde_json::to_vec_pretty(&descriptor).unwrap()).unwrap();
    path
}

fn directory_names(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn bake_package_commits_a_validated_asciiwall_that_imports_and_replays_the_clip() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let descriptor = package_descriptor(&fixture, serde_json::json!({}));
    let descriptor_arg = descriptor.to_str().unwrap();
    let recipe = [
        "--fps",
        "10",
        "--duration",
        "1s",
        "--seed",
        "7",
        "--width",
        "24",
        "--package-descriptor",
        descriptor_arg,
    ];
    // The format is inferred from the `.asciiwall` extension.
    let first = fixture.path("baked.asciiwall");
    let response = assert_ok(&bake(&fixture, &source, &first, &recipe));
    let result = &response["result"];
    assert_eq!(result["recipe"]["format"], "package");
    assert!(
        result["recipe"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("baked ASCII clip"))
    );
    let bytes = fs::read(&first).unwrap();
    assert!(
        bytes.starts_with(b"PK\x03\x04"),
        "a ZIP package, not a renamed clip"
    );
    let receipt = &result["receipt"];
    assert_eq!(receipt["outcome"], "committed");
    assert_eq!(receipt["target"], "package");
    assert_eq!(receipt["validation"]["passed"], true);
    assert_eq!(
        receipt["validation"]["reader"],
        "ascii-package import validator"
    );
    assert_eq!(receipt["output_bytes"], bytes.len());
    assert_eq!(receipt["replaced_existing"], false);
    assert!(
        receipt["backend"]
            .as_str()
            .unwrap()
            .starts_with("ascii-package/")
    );
    // The clip went through its own transaction and reader before it was packed.
    let clip_receipt = &result["clip_receipt"];
    assert_eq!(clip_receipt["outcome"], "packaged");
    assert_eq!(clip_receipt["target"], "ascii-clip");
    assert_eq!(clip_receipt["path"], "media/bake.ascii-clip");
    assert_eq!(clip_receipt["validation"]["reader"], "ascii-clip reader");
    let package = &result["package"];
    assert_eq!(package["schema"], "asciiwall.pack-receipt/1");
    assert_eq!(package["validated"], true);
    assert_eq!(package["licenses"], serde_json::json!(["CC0-1.0"]));
    let entries: Vec<&str> = package["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        entries,
        ["licenses/cc0.txt", "manifest.json", "media/bake.ascii-clip"]
    );
    assert!(result["resource_isolation"].is_string());

    // Deterministic: the same recipe and descriptor give the same package bytes.
    let second = fixture.path("again.asciiwall");
    let again = assert_ok(&bake(
        &fixture,
        &source,
        &second,
        &[&recipe[..], &["--format", "package"]].concat(),
    ));
    assert_eq!(fs::read(&second).unwrap(), bytes);
    assert_eq!(
        again["result"]["receipt"]["output_digest_sha256"],
        receipt["output_digest_sha256"]
    );

    // The shared validator and the library import accept it, and the installed clip replays.
    let root = fixture.path("root");
    let validated = run(args(&["--json", "package", "validate"], &[&first]));
    assert_eq!(code(&validated), 0, "{}", json(&validated));
    assert_eq!(json(&validated)["result"]["valid"], true);
    let imported = run(args(
        &["--json", "package", "import"],
        &[&first, Path::new("--data-root"), &root],
    ));
    assert_eq!(code(&imported), 0, "{}", json(&imported));
    let location = json(&imported)["result"]["location"]
        .as_str()
        .unwrap()
        .to_owned();
    let installed = location
        .split('/')
        .fold(root.join("library"), |path, part| path.join(part));
    let clip_bytes = fs::read(installed.join("media").join("bake.ascii-clip")).unwrap();
    assert_eq!(clip_receipt["output_bytes"], clip_bytes.len());
    let clip = ascii_media::parse_ascii_clip(&clip_bytes).unwrap();
    assert_eq!(clip.frames().len(), 10);
    assert_eq!(clip.columns(), 24);
    assert_eq!(
        fs::read(installed.join("licenses").join("cc0.txt")).unwrap(),
        b"CC0 1.0 Universal\n"
    );

    // No private clip staging or package staging is left beside the outputs.
    assert_eq!(
        directory_names(fixture.dir.path()),
        [
            "again.asciiwall",
            "baked.asciiwall",
            "font.ttf",
            "pkg",
            "root",
            "source.png"
        ]
    );
}

#[test]
fn bake_package_refuses_bad_descriptors_before_touching_the_destination() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let destination = fixture.path("existing.asciiwall");
    fs::write(&destination, b"original").unwrap();
    let attempt = |descriptor: &Path| {
        bake(
            &fixture,
            &source,
            &destination,
            &[
                "--duration",
                "500ms",
                "--fps",
                "4",
                "--overwrite",
                "--package-descriptor",
                descriptor.to_str().unwrap(),
            ],
        )
    };
    let cases: [(serde_json::Value, i32, &str); 5] = [
        (
            serde_json::json!({ "license_files": ["../outside.txt"] }),
            3,
            "portable package path",
        ),
        (
            serde_json::json!({ "license_files": ["licenses/missing.txt"] }),
            3,
            "cannot be read",
        ),
        (
            serde_json::json!({ "license_files": [] }),
            3,
            "at least one license file",
        ),
        (
            serde_json::json!({ "entrypoint": "run.exe" }),
            3,
            "unknown key",
        ),
        // The shared manifest validator rejects an invalid identity after the clip is baked,
        // still before the destination's transaction starts.
        (serde_json::json!({ "id": "Not An Id" }), 3, ""),
    ];
    for (extra, expected, message) in cases {
        let descriptor = package_descriptor(&fixture, extra.clone());
        let output = attempt(&descriptor);
        assert_eq!(code(&output), expected, "{extra}: {}", json(&output));
        let text = json(&output)["error"]["message"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(text.contains(message), "{extra}: {text}");
        assert_eq!(fs::read(&destination).unwrap(), b"original", "{extra}");
    }
    // Package-only and video-only options are refused for the other formats.
    let descriptor = package_descriptor(&fixture, serde_json::json!({}));
    let missing = bake(
        &fixture,
        &source,
        &destination,
        &["--duration", "1s", "--overwrite"],
    );
    assert_eq!(code(&missing), 2);
    let encoder = attempt_with(
        &fixture,
        &source,
        &destination,
        &descriptor,
        &["--encoder", "gif"],
    );
    assert_eq!(code(&encoder), 2);
    let clip = bake(
        &fixture,
        &source,
        &fixture.path("plain.ascii-clip"),
        &[
            "--duration",
            "1s",
            "--package-descriptor",
            descriptor.to_str().unwrap(),
        ],
    );
    assert_eq!(code(&clip), 2);
    assert_eq!(fs::read(&destination).unwrap(), b"original");
    assert_eq!(
        directory_names(fixture.dir.path()),
        ["existing.asciiwall", "font.ttf", "pkg", "source.png"],
        "no staging is left behind"
    );
}

fn attempt_with(
    fixture: &Fixture,
    source: &Path,
    destination: &Path,
    descriptor: &Path,
    extra: &[&str],
) -> Output {
    let mut arguments = vec![
        "--duration",
        "1s",
        "--overwrite",
        "--package-descriptor",
        descriptor.to_str().unwrap(),
    ];
    arguments.extend_from_slice(extra);
    bake(fixture, source, destination, &arguments)
}

#[test]
fn bake_package_overwrite_and_cancellation_keep_the_original_until_commit() {
    let fixture = Fixture::new();
    let source = fixture.path("source.png");
    let descriptor = package_descriptor(&fixture, serde_json::json!({}));
    let destination = fixture.path("existing.asciiwall");
    fs::write(&destination, b"original").unwrap();
    // Without --overwrite the existing destination is a usage error.
    let no_overwrite = bake(
        &fixture,
        &source,
        &destination,
        &[
            "--duration",
            "1s",
            "--package-descriptor",
            descriptor.to_str().unwrap(),
        ],
    );
    assert_eq!(code(&no_overwrite), 2);
    assert_eq!(fs::read(&destination).unwrap(), b"original");

    // A cancelled bake keeps the original and leaves no staging.
    let cancellation = Arc::new(CancellationToken::new());
    cancellation.cancel();
    let font = fixture.path("font.ttf");
    let arguments = [
        "asciiwall",
        "bake",
        source.to_str().unwrap(),
        "--output",
        destination.to_str().unwrap(),
        "--font",
        font.to_str().unwrap(),
        "--duration",
        "1s",
        "--overwrite",
        "--package-descriptor",
        descriptor.to_str().unwrap(),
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

    // A successful --overwrite replaces it only with a validated package.
    let replaced = assert_ok(&attempt_with(
        &fixture,
        &source,
        &destination,
        &descriptor,
        &["--fps", "4", "--width", "16"],
    ));
    assert_eq!(replaced["result"]["receipt"]["replaced_existing"], true);
    assert!(fs::read(&destination).unwrap().starts_with(b"PK\x03\x04"));
    assert_eq!(
        directory_names(fixture.dir.path()),
        ["existing.asciiwall", "font.ttf", "pkg", "source.png"],
        "no staging is left behind"
    );
}
