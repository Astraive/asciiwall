//! `bake` without `--font` uses the built-in `builtin-mono` face: the clip is byte-identical
//! across runs, working directories and output names, and the result records where the font
//! came from. `--font` keeps the local-font checks and never reports the font's path.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

#[allow(dead_code)]
#[path = "../../../crates/ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

const REPERTOIRE: &str = " .:-=+*#%@";

/// SHA-256 of the clip baked from [`gradient_png`] with [`RECIPE`] and the built-in face.
/// Pinned so a different host, toolchain or build cannot silently produce other bytes.
const GOLDEN_CLIP_SHA256: &str = "f43af85083913bc557aa387e65d35218fd8f586f33fab4cc56aea0b577ed2f1e";

const RECIPE: &[&str] = &[
    "--format",
    "ascii-clip",
    "--fps",
    "5",
    "--duration",
    "1s",
    "--seed",
    "3",
    "--width",
    "32",
];

/// A 96x64 RGB image whose luminance rises left to right and top to bottom, so the bake uses
/// most of the repertoire. Encoded by the pinned `png` crate, so its bytes are fixed.
fn gradient_png() -> Vec<u8> {
    let (width, height) = (96u32, 64u32);
    let mut pixels = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let value = u8::try_from((x * 255 / (width - 1) + y * 255 / (height - 1)) / 2).unwrap();
            pixels.extend_from_slice(&[value, value, value]);
        }
    }
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&pixels).unwrap();
    drop(writer);
    encoded
}

fn run(directory: &Path, arguments: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .current_dir(directory)
        .args(arguments)
        .output()
        .expect("CLI process starts")
}

fn ok_json(output: &Output) -> serde_json::Value {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout is one JSON object")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

struct Workspace {
    dir: tempfile::TempDir,
}

impl Workspace {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("source.png"), gradient_png()).unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn bake(&self, output: &str, extra: &[&OsStr]) -> Output {
        let source = self.path("source.png");
        let output = self.path(output);
        let mut arguments: Vec<&OsStr> = vec![
            OsStr::new("--json"),
            OsStr::new("bake"),
            source.as_os_str(),
            OsStr::new("--output"),
            output.as_os_str(),
        ];
        arguments.extend(RECIPE.iter().map(OsStr::new));
        arguments.extend_from_slice(extra);
        run(self.dir.path(), &arguments)
    }
}

#[test]
fn bake_without_font_uses_builtin_mono_and_is_byte_identical() {
    let (first, second) = (Workspace::new(), Workspace::new());
    let a = ok_json(&first.bake("a.ascii-clip", &[]));
    let b = ok_json(&second.bake("another-name.ascii-clip", &[]));
    let clip = fs::read(first.path("a.ascii-clip")).unwrap();
    assert_eq!(
        clip,
        fs::read(second.path("another-name.ascii-clip")).unwrap(),
        "independent bakes in different directories write the same bytes"
    );
    let digest = hex(&Sha256::digest(&clip));
    assert_eq!(digest, GOLDEN_CLIP_SHA256, "pinned cross-host clip digest");

    let result = &a["result"];
    assert_eq!(result["recipe"], b["result"]["recipe"]);
    assert_eq!(result["font"], b["result"]["font"]);
    assert_eq!(
        result["receipt"]["output_digest_sha256"],
        b["result"]["receipt"]["output_digest_sha256"]
    );
    assert_eq!(result["receipt"]["output_digest_sha256"], digest);
    assert_eq!(
        result["receipt"]["source_digest_sha256"],
        b["result"]["receipt"]["source_digest_sha256"]
    );

    let font = &result["font"];
    assert_eq!(font["source"], "builtin");
    assert_eq!(font["face"], "builtin-mono");
    assert_eq!(font["design_version"], 1);
    assert_eq!(font["license"], "MIT");
    assert_eq!(font["redistributable"], true);
    assert_eq!(
        font["glyph_table_sha256"], result["receipt"]["font_fingerprint"],
        "the clip names the built-in table it was baked with"
    );
    let recipe = &result["recipe"];
    assert_eq!(recipe["font_recorded"], false);
    assert_eq!(recipe["font"]["source"], "builtin");
    assert_eq!(recipe["font"]["face"], "builtin-mono");

    let parsed = ascii_media::parse_ascii_clip(&clip).unwrap();
    assert_eq!(parsed.frames().len(), 5);
    assert_eq!(parsed.columns(), 32);
    let mut glyphs = parsed.glyphs().to_vec();
    glyphs.sort_unstable();
    let mut expected: Vec<char> = REPERTOIRE.chars().collect();
    expected.sort_unstable();
    assert_eq!(glyphs, expected, "the clip carries the bake repertoire");
    assert_eq!(parsed.glyphs()[0], ' ', "glyph 0 is the blank cell");
    assert_eq!(parsed.glyphs().last(), Some(&'@'), "densest glyph last");
}

#[test]
fn bake_with_font_reports_local_provenance_without_the_path() {
    let workspace = Workspace::new();
    let font_bytes = synthetic_font::default_repertoire_font();
    let font = workspace.path("private-font-name.ttf");
    fs::write(&font, &font_bytes).unwrap();
    let output = workspace.bake(
        "local.ascii-clip",
        &[OsStr::new("--font"), font.as_os_str()],
    );
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let response = ok_json(&output);
    let provenance = &response["result"]["font"];
    assert_eq!(provenance["source"], "local-file");
    assert_eq!(provenance["file_sha256"], hex(&Sha256::digest(&font_bytes)));
    assert_eq!(provenance["file_bytes"], font_bytes.len());
    assert_eq!(provenance["redistributable"], serde_json::Value::Null);
    assert!(provenance.get("face").is_none());
    assert!(
        !stdout.contains("private-font-name"),
        "the font path is not reported"
    );
    assert_eq!(response["result"]["recipe"]["font_recorded"], true);
    assert_eq!(response["result"]["recipe"]["font"]["source"], "local-file");

    let builtin = ok_json(&workspace.bake("builtin.ascii-clip", &[]));
    assert_ne!(
        provenance["glyph_table_sha256"],
        builtin["result"]["font"]["glyph_table_sha256"]
    );
    assert_ne!(
        response["result"]["receipt"]["source_digest_sha256"],
        builtin["result"]["receipt"]["source_digest_sha256"],
        "the recipe digest distinguishes the font source"
    );
}

#[test]
fn font_option_keeps_the_local_font_checks() {
    let workspace = Workspace::new();
    fs::write(workspace.path("not-a-font.ttf"), b"plain text, not a font").unwrap();
    fs::create_dir(workspace.path("font-dir")).unwrap();
    for (font, category) in [
        ("not-a-font.ttf", "validation"),
        ("font-dir", "validation"),
        ("missing.ttf", "io"),
    ] {
        let path = workspace.path(font);
        let output = workspace.bake("out.ascii-clip", &[OsStr::new("--font"), path.as_os_str()]);
        assert_ne!(output.status.code(), Some(0), "{font}");
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["status"], "error", "{font}");
        assert_eq!(
            response["error"]["category"], category,
            "{font}: {response}"
        );
        assert!(!workspace.path("out.ascii-clip").exists(), "{font}");
    }
    let empty = workspace.bake("out.ascii-clip", &[OsStr::new("--font"), OsStr::new("")]);
    assert_eq!(empty.status.code(), Some(2));
    assert!(!workspace.path("out.ascii-clip").exists());
}

#[test]
fn bake_package_without_font_is_reproducible() {
    let workspace = Workspace::new();
    fs::create_dir_all(workspace.path("pkg/licenses")).unwrap();
    fs::write(
        workspace.path("pkg/licenses/cc0.txt"),
        "CC0 1.0 Universal\n",
    )
    .unwrap();
    let descriptor = workspace.path("pkg/package.json");
    fs::write(
        &descriptor,
        serde_json::to_vec_pretty(&serde_json::json!({
            "id": "org.example.builtin-gradient",
            "version": "1.0.0",
            "name": "Builtin Gradient",
            "summary": "A gradient baked with the built-in face.",
            "authors": [{ "name": "Fixture Author" }],
            "license": "CC0-1.0",
            "license_files": ["licenses/cc0.txt"],
        }))
        .unwrap(),
    )
    .unwrap();
    let mut archives = Vec::new();
    for name in ["one.asciiwall", "two.asciiwall"] {
        let source = workspace.path("source.png");
        let output = workspace.path(name);
        let arguments: Vec<&OsStr> = vec![
            OsStr::new("--json"),
            OsStr::new("bake"),
            source.as_os_str(),
            OsStr::new("--output"),
            output.as_os_str(),
            OsStr::new("--duration"),
            OsStr::new("1s"),
            OsStr::new("--fps"),
            OsStr::new("5"),
            OsStr::new("--width"),
            OsStr::new("24"),
            OsStr::new("--package-descriptor"),
            descriptor.as_os_str(),
        ];
        let response = ok_json(&run(workspace.dir.path(), &arguments));
        assert_eq!(response["result"]["font"]["face"], "builtin-mono");
        assert_eq!(response["result"]["clip_receipt"]["outcome"], "packaged");
        archives.push(fs::read(&output).unwrap());
    }
    assert_eq!(archives[0], archives[1], "package bytes are reproducible");
}
