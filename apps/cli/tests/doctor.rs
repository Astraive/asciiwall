//! IMG-003: `asciiwall doctor` reports build-accurate image/animation capabilities.

use std::process::Command;

use serde_json::Value;

fn run(args: &[&str]) -> (i32, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .args(args)
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        String::from_utf8(output.stdout).unwrap(),
    )
}

#[test]
fn doctor_json_gates_unsupported_animation_codecs() {
    let (code, stdout) = run(&["--json", "doctor"]);
    assert_eq!(code, 0);
    let status: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(status["schema_version"], 1);
    assert_eq!(status["command"], "doctor");
    assert_eq!(status["status"], "ok");
    let result = &status["result"];
    assert_eq!(result["image"]["gif"]["animated"], true);
    assert_eq!(result["image"]["png"]["apng_16bit"], true);
    assert_eq!(result["image"]["webp"]["animated"], false);
    assert_eq!(result["animation"]["max_frames"], 256);
    assert!(
        result["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line.as_str().unwrap().starts_with("webp animated gate:"))
    );
}

#[test]
fn doctor_human_output_names_each_gated_variant() {
    let (code, stdout) = run(&["doctor"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("gif animated: supported"));
    assert!(stdout.contains("webp animated: unsupported"));
    assert!(stdout.contains("animation timeline: frame floor 10 ms"));
    let (code, quiet) = run(&["--quiet", "doctor"]);
    assert_eq!(code, 0);
    assert!(quiet.is_empty());
}

#[test]
fn doctor_reports_exact_video_capabilities_in_both_outputs() {
    let (code, stdout) = run(&["--json", "doctor"]);
    assert_eq!(code, 0);
    let status: Value = serde_json::from_str(&stdout).unwrap();
    let video = &status["result"]["video"];
    // The CLI links no FFmpeg decoder, so the report must not claim any decode codec; the
    // pure-Rust GIF and APNG encoders are the only encoders.
    assert_eq!(video["decoder_built"], false);
    assert_eq!(video["encoders"], 2);
    assert_eq!(video["encoder_names"], serde_json::json!(["gif", "apng"]));
    assert_eq!(video["zero_copy_interop"], false);
    let lines: Vec<&str> = video["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap())
        .collect();
    assert!(lines.contains(&"video decoder built: false"));
    assert!(lines.contains(&"encode: gif gif-lzw rgb8 profile<=0 alpha=false lossless=false"));
    assert!(lines.contains(&"encode: apng png-deflate rgb8 profile<=0 alpha=false lossless=true"));
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("h264") || line.contains("vp9"))
    );
    assert!(lines.iter().any(|line| line.starts_with("audio playback:")));

    let (code, human) = run(&["doctor"]);
    assert_eq!(code, 0);
    assert!(human.contains("video decode capabilities"));
    assert!(human.contains("video decoder built: false"));
    assert!(human.contains("decode: none"));
}
