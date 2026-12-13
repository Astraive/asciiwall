//! CLI-005: atomic configuration, redacted diagnostics and safe cache control.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ascii_runtime::cache::{
    CacheIdentity, CellGeometry, ContentDigest, ConversionKey, DerivedCache, FitCrop, FitMode,
    FontHinting, FontRasterSettings, GridSize, Rgba8, SourceContent,
};
use serde_json::Value;

#[allow(dead_code)]
#[path = "../../../crates/ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("private-alice-root")
    }

    fn settings(&self) -> PathBuf {
        self.root().join("config").join("settings.toml")
    }

    fn run(&self, args: &[&str]) -> (i32, Value, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
            .arg("--json")
            .arg("--data-root")
            .arg(self.root())
            .args(args)
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
        (output.status.code().unwrap(), value, stdout)
    }
}

fn bytes(path: &Path) -> Option<Vec<u8>> {
    fs::read(path).ok()
}

#[test]
fn set_get_reset_and_explain_use_the_typed_registry() {
    let env = Env::new();
    let (code, status, _) = env.run(&["config", "get", "conversion.matcher"]);
    assert_eq!(code, 0);
    assert_eq!(status["result"]["value"], "density");
    assert_eq!(status["result"]["source"], "default");

    let (code, status, _) = env.run(&["config", "set", "conversion.matcher", "structural"]);
    assert_eq!(code, 0, "{status}");
    assert_eq!(status["result"]["revision"], 1);

    let (_, status, _) = env.run(&["config", "get", "conversion.matcher"]);
    assert_eq!(status["result"]["value"], "structural");
    assert_eq!(status["result"]["source"], "assignment");

    let (code, status, _) = env.run(&["config", "explain", "conversion.matcher"]);
    assert_eq!(code, 0);
    assert_eq!(status["result"]["default"], "density");
    assert_eq!(status["result"]["saved"], "structural");
    assert_eq!(status["result"]["type"]["kind"], "enum");

    let (code, status, _) = env.run(&["config", "reset", "conversion.matcher"]);
    assert_eq!(code, 0);
    assert_eq!(status["result"]["revision"], 2);
    let (_, status, _) = env.run(&["config", "get", "conversion.matcher"]);
    assert_eq!(status["result"]["value"], "density");
    assert_eq!(status["result"]["source"], "default");

    let (code, status, _) = env.run(&["config", "get", "no.such-key"]);
    assert_eq!(code, 3);
    assert_eq!(status["error"]["code"], "config.unknown-key");
}

#[test]
fn invalid_batch_never_partially_writes() {
    let env = Env::new();
    assert_eq!(
        env.run(&["config", "set", "conversion.sample", "bilinear"])
            .0,
        0
    );
    let before = bytes(&env.settings()).expect("settings written");

    let batch = env.dir.path().join("batch.json");
    // The first entry is valid; the second is out of range, so neither may be persisted.
    fs::write(
        &batch,
        r#"{"conversion.matcher": "structural", "conversion.contrast": 99.0}"#,
    )
    .unwrap();
    let (code, status, _) = env.run(&["config", "apply", batch.to_str().unwrap()]);
    assert_eq!(code, 3);
    assert_eq!(status["error"]["code"], "config.invalid-value");
    assert_eq!(bytes(&env.settings()).unwrap(), before);

    fs::write(&batch, r#"{"conversion.matcher": "bogus-matcher"}"#).unwrap();
    assert_eq!(env.run(&["config", "apply", batch.to_str().unwrap()]).0, 3);
    fs::write(
        &batch,
        r#"{"conversion.matcher": "structural", "no.such": 1}"#,
    )
    .unwrap();
    assert_eq!(env.run(&["config", "apply", batch.to_str().unwrap()]).0, 3);
    fs::write(&batch, "[1, 2]").unwrap();
    assert_eq!(env.run(&["config", "apply", batch.to_str().unwrap()]).0, 3);
    assert_eq!(bytes(&env.settings()).unwrap(), before);

    // The same entries with a valid value commit together as exactly one revision.
    fs::write(
        &batch,
        r#"{"conversion.matcher": "structural", "conversion.contrast": 2.0, "conversion.sample": null}"#,
    )
    .unwrap();
    let (code, status, _) = env.run(&["config", "apply", batch.to_str().unwrap()]);
    assert_eq!(code, 0, "{status}");
    assert_eq!(status["result"]["revision"], 2);
    let (_, status, _) = env.run(&["config", "get", "conversion.sample"]);
    assert_eq!(status["result"]["source"], "default");
}

#[test]
fn stale_revision_conflict_is_stable_and_writes_nothing() {
    let env = Env::new();
    assert_eq!(
        env.run(&["config", "set", "conversion.matcher", "structural"])
            .0,
        0
    );
    let before = bytes(&env.settings()).unwrap();
    let args = [
        "config",
        "set",
        "conversion.matcher",
        "density",
        "--expect-revision",
        "0",
    ];
    let (code, first, first_text) = env.run(&args);
    let (code_again, _, second_text) = env.run(&args);
    assert_eq!((code, code_again), (12, 12));
    assert_eq!(first["error"]["code"], "config.revision-conflict");
    assert_eq!(first["result"]["expected"], 0);
    assert_eq!(first["result"]["current"], 1);
    assert_eq!(first_text, second_text);
    assert_eq!(bytes(&env.settings()).unwrap(), before);

    let args = [
        "config",
        "set",
        "conversion.matcher",
        "density",
        "--expect-revision",
        "1",
    ];
    assert_eq!(env.run(&args).0, 0);
}

#[test]
fn doctor_export_is_versioned_redacted_and_local() {
    let env = Env::new();
    fs::create_dir_all(env.root()).unwrap();
    let export = env.root().join("serial-ABC123-export.json");
    let (code, status, stdout) = env.run(&["doctor", "--export", export.to_str().unwrap()]);
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(status["result"]["export"]["uploaded"], false);
    assert_eq!(status["result"]["report_version"], 1);
    assert!(!stdout.contains("private-alice") && !stdout.contains("ABC123"));

    let text = fs::read_to_string(&export).unwrap();
    let document: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(document["report_version"], 1);
    assert_eq!(document["export"]["redacted"], true);
    assert_eq!(document["permissions"][0]["id"], "screen-capture");
    assert!(
        document["codecs"]
            .as_array()
            .is_some_and(|codecs| !codecs.is_empty())
    );
    for private in [
        "private-alice",
        "ABC123",
        "asciiwall-cli",
        "--export",
        "--data-root",
    ] {
        assert!(!text.contains(private), "export leaked {private}");
    }
    for candidate in document["adapters"]["candidates"].as_array().unwrap() {
        assert_eq!(candidate["name"], "<redacted>");
    }

    // An existing export is never replaced.
    let (code, status, _) = env.run(&["doctor", "--export", export.to_str().unwrap()]);
    assert_eq!(code, 12);
    assert_eq!(status["error"]["code"], "doctor.export-exists");
    assert_eq!(fs::read_to_string(&export).unwrap(), text);
}

#[test]
fn doctor_never_recommends_unrelated_capture_rights() {
    let env = Env::new();
    let (code, _, stdout) = env.run(&["doctor"]);
    assert_eq!(code, 0);
    let lowered = stdout.to_lowercase();
    assert!(!lowered.contains("grant screen"), "{stdout}");
    assert!(lowered.contains("never searches the filesystem"));
}

#[test]
fn missing_source_prompts_locate_without_crawling() {
    let env = Env::new();
    let missing = env.dir.path().join("missing-source.png");
    let font = env.dir.path().join("font.ttf");
    fs::write(&font, synthetic_font::default_repertoire_font()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .arg("--json")
        .arg("convert")
        .arg(&missing)
        .arg("--font")
        .arg(&font)
        .arg("--output")
        .arg(env.dir.path().join("out.txt"))
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_ne!(output.status.code().unwrap(), 0);
    assert!(stdout.contains("Locate"), "{stdout}");
    assert!(
        stdout.contains("does not search the filesystem"),
        "{stdout}"
    );
    assert!(!stdout.contains("missing-source"), "{stdout}");
}

fn identity(byte: u8) -> CacheIdentity {
    let digest = |value: u8| ContentDigest([value; 32]);
    CacheIdentity::Conversion(ConversionKey {
        source: SourceContent::Digest(digest(byte)),
        decode_version: "decode-1".to_owned(),
        orientation_version: "orientation-1".to_owned(),
        color_version: "color-1".to_owned(),
        algorithm_version: "raster-1".to_owned(),
        font_digest: digest(2),
        font_raster_settings: FontRasterSettings {
            size_millipoints: 12_000,
            horizontal_scale_milli: 1_000,
            vertical_scale_milli: 1_000,
            hinting: FontHinting::Default,
            antialias: true,
            subpixel: false,
            extra_parameters: Vec::new(),
        },
        glyphs: vec![" ".to_owned(), "#".to_owned()],
        grid: GridSize {
            columns: 4,
            rows: 4,
        },
        fit_crop: FitCrop {
            mode: FitMode::Fit,
            crop: None,
        },
        sampling_identity_digest: digest(4),
        sampling_filter: "area".to_owned(),
        cell_geometry: CellGeometry {
            cell_width_milli_px: 8_000,
            cell_height_milli_px: 16_000,
        },
        patch_dimensions: None,
        palette: vec![Rgba8 {
            red: 0,
            green: 0,
            blue: 0,
            alpha: 255,
        }],
        settings_digest: digest(3),
    })
}

#[test]
fn cache_clear_removes_only_unleased_derived_data() {
    let env = Env::new();
    let root = env.root();
    let projects = root.join("projects").join("my-project");
    let library = root.join("library").join("pkg");
    fs::create_dir_all(&projects).unwrap();
    fs::create_dir_all(&library).unwrap();
    fs::write(projects.join("project.json"), b"keep").unwrap();
    fs::write(library.join("manifest.json"), b"keep").unwrap();
    let source = env.dir.path().join("user-source.png");
    fs::write(&source, b"source").unwrap();

    let cache = DerivedCache::open(root.join("cache"), 1 << 20).unwrap();
    cache.store(identity(1), b"aaaa").unwrap();
    cache.store(identity(2), b"bbbb").unwrap();
    let mut lease = cache.lease(&identity(1)).unwrap();
    let pinned = lease.path().to_path_buf();

    let (code, status, stdout) = env.run(&["cache", "clear"]);
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(status["result"]["complete"], false, "{stdout}");
    assert!(status["result"]["retained_bytes"].as_u64().unwrap() >= 4);
    assert!(pinned.exists(), "leased cache file must survive");
    assert!(cache.lease(&identity(2)).is_err(), "unleased entry removed");
    assert_eq!(fs::read(projects.join("project.json")).unwrap(), b"keep");
    assert_eq!(fs::read(library.join("manifest.json")).unwrap(), b"keep");
    assert_eq!(fs::read(&source).unwrap(), b"source");

    // Once the lease is acknowledged the remainder is clearable.
    lease.acknowledge().unwrap();
    drop(cache);
    let (code, status, _) = env.run(&["cache", "clear"]);
    assert_eq!(code, 0);
    assert_eq!(status["result"]["complete"], true);
    assert!(!pinned.exists());
    assert_eq!(fs::read(projects.join("project.json")).unwrap(), b"keep");
}

#[test]
fn cache_clear_without_a_cache_is_a_noop() {
    let env = Env::new();
    let (code, status, _) = env.run(&["cache", "clear"]);
    assert_eq!(code, 0);
    assert_eq!(status["result"]["complete"], true);
    assert!(!env.root().join("cache").exists());
}
