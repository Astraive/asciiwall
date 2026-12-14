//! `asciiwall reset cache|factory` (QA-118 EC-090): user-facing reset through the real executor.
//!
//! Every run uses an isolated `--data-root` in a temporary directory; nothing outside it is read
//! or written.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;

use ascii_library::{InstallOptions, Library, Ownership};
use ascii_package::{CancelToken, ImportOptions, LibraryRoot};
use serde_json::{Value, json};

const SCENE: &str = include_str!("../../../crates/ascii-package/tests/fixtures/scene.json");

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
        self.dir.path().join("root")
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
            .args(args)
            .arg("--json")
            .arg("--data-root")
            .arg(self.root())
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        (
            output.status.code().unwrap(),
            serde_json::from_str(text.trim()).unwrap_or(Value::Null),
        )
    }

    /// Packs a small scene package with the CLI and returns its bytes.
    fn archive(&self) -> Vec<u8> {
        let source = self.dir.path().join("source");
        fs::create_dir_all(source.join("licenses")).unwrap();
        fs::write(source.join("scene.json"), SCENE).unwrap();
        fs::write(source.join("licenses/example.txt"), "CC0 fixture\n").unwrap();
        let descriptor = json!({
            "format": "asciiwall", "format_version": "1.0",
            "id": "org.asciiwall.examples.reset", "version": "1.0.0",
            "name": "Reset fixture", "summary": "Reset fixture.",
            "authors": [{ "name": "Fixture Author" }], "license": "CC0-1.0",
            "license_files": ["licenses/example.txt"],
            "engine": { "min_version": "0.1.0", "features_required": ["scene-v1"] },
            "source": { "kind": "scene", "path": "scene.json" },
            "settings": {}, "capabilities": { "required": [], "optional": [] }, "tags": []
        });
        fs::write(
            source.join("manifest.source.json"),
            serde_json::to_vec_pretty(&descriptor).unwrap(),
        )
        .unwrap();
        let archive = self.dir.path().join("reset.asciiwall");
        let (code, value) = self.run(&[
            "package",
            "pack",
            source.to_str().unwrap(),
            "--output",
            archive.to_str().unwrap(),
        ]);
        assert_eq!(code, 0, "{value}");
        fs::read(archive).unwrap()
    }
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn factory_reset_previews_without_confirm_then_keeps_referenced_originals() {
    let env = Env::new();
    let root = env.root();
    let settings = root.join("config").join("settings.toml");
    let derived = root.join("cache").join("thumbnails").join("derived.bin");
    let log = root.join("logs").join("asciiwall.log");
    // A user original that happens to live inside the cache root, referenced by the library.
    let original = root.join("cache").join("user-kept").join("scan.png");
    write(&settings, b"schema_version = 1\n");
    write(&derived, b"derived");
    write(&log, b"redacted log");
    write(&original, b"user original bytes");

    let library_dir = root.join("library");
    fs::create_dir_all(&library_dir).unwrap();
    let mut library = Library::open(LibraryRoot::open(&library_dir).unwrap()).unwrap();
    library
        .import_archive(
            &mut Cursor::new(env.archive()),
            &CancelToken::new(),
            &ImportOptions::default(),
            &InstallOptions {
                ownership: Ownership::ReferencedOriginal,
                original_path: Some(original.to_string_lossy().into_owned()),
                ..InstallOptions::default()
            },
        )
        .expect("fixture import");
    drop(library);

    // Without --confirm: preview only (permission status), nothing deleted.
    let (code, value) = env.run(&["reset", "factory"]);
    assert_eq!(code, 5, "{value}");
    assert_eq!(value["result"]["confirmed"], false, "{value}");
    assert_eq!(value["result"]["referenced_originals"], 1, "{value}");
    assert!(settings.exists() && derived.exists() && log.exists());

    // Confirmed factory reset: settings, caches and logs go; the original stays.
    let (code, value) = env.run(&["reset", "factory", "--confirm"]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["kept_originals"], 1, "{value}");
    assert!(!settings.exists(), "settings survived");
    assert!(!derived.exists(), "derived cache survived");
    assert!(!log.exists(), "log survived");
    assert_eq!(fs::read(&original).unwrap(), b"user original bytes");
    // The managed library was not requested and is intact.
    let library = Library::open(LibraryRoot::open(&library_dir).unwrap()).unwrap();
    assert_eq!(library.len(), 1);
    // No local path is printed.
    assert!(!value.to_string().contains("user-kept"), "{value}");
}

#[test]
fn cache_reset_clears_only_derived_data() {
    let env = Env::new();
    let root = env.root();
    let settings = root.join("config").join("settings.toml");
    let derived = root.join("cache").join("frames").join("f.bin");
    let catalog = root.join("catalog").join("index.json");
    write(&settings, b"schema_version = 1\n");
    write(&derived, b"derived");
    write(&catalog, b"{}");
    let (code, value) = env.run(&["reset", "cache", "--confirm"]);
    assert_eq!(code, 0, "{value}");
    assert!(settings.exists(), "cache reset removed settings");
    assert!(!derived.exists() && !catalog.exists());
}

#[test]
fn reset_is_refused_when_the_library_index_was_rebuilt() {
    let env = Env::new();
    let root = env.root();
    let library_dir = root.join("library");
    fs::create_dir_all(library_dir.join(".index")).unwrap();
    // A corrupt index: referenced originals are unknown, so the reset must not guess.
    fs::write(
        library_dir.join(".index").join("library-index.json"),
        b"not json",
    )
    .unwrap();
    let settings = root.join("config").join("settings.toml");
    write(&settings, b"schema_version = 1\n");
    let (code, value) = env.run(&["reset", "factory", "--confirm"]);
    assert_eq!(code, 12, "{value}");
    assert_eq!(value["error"]["code"], "reset.library-rebuilt", "{value}");
    assert!(settings.exists(), "nothing may be deleted");
}
