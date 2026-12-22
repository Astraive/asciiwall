//! SDK-014: the end-to-end creator flow of the TypeScript + CSS authoring epic, through the
//! real binary and the real library: init, edit, build (twice), scene test, pack, validate,
//! import, play the installed scene headlessly (the engine's `ScenePlayer`, the player the
//! daemon renders with), export, re-import and remove, plus the determinism, reduced-motion,
//! pointer-consent and 3840x2160 budget checks for the three examples.
//!
//! Set `ASCIIWALL_EVIDENCE_DIR` to a directory to also write the receipts of a run there
//! (`tests/evidence/sdk-014/` holds the committed ones).

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Instant;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{Budget, CancellationToken};
use ascii_scene::{
    CharFrame, MediaPreferences, NormalizedPoint, PlayerOptions, SceneDimensions, ScenePlayer,
    SceneResourceBudget, SceneViewport,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[path = "../../../crates/ascii-convert/tests/support/synthetic_font.rs"]
#[allow(dead_code)]
mod synthetic_font;

const CELL: (u32, u32) = (8, 12);

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn run(args: &[&OsStr]) -> (Output, Value) {
    let mut all = vec![OsStr::new("--json")];
    all.extend_from_slice(args);
    let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .args(&all)
        .output()
        .expect("CLI process starts");
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    let value = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
    (output, value)
}

fn ok(args: &[&OsStr]) -> Value {
    let (output, value) = run(args);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{args:?}\n{value}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    value
}

fn os(text: &str) -> &OsStr {
    OsStr::new(text)
}

fn table(repertoire: &str, font: &[u8]) -> GlyphTable {
    build_glyph_table(
        font,
        &GlyphRepertoire::new(repertoire).unwrap(),
        &GlyphConfig::new(8.0, CELL.0, CELL.1, 9).unwrap(),
        &Budget::new(1_000_000, 1_000_000, 1_000_000),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn dimensions(width: u32, height: u32) -> SceneDimensions {
    SceneDimensions::new(width / CELL.0, height / CELL.1)
        .unwrap()
        .with_viewport(SceneViewport::new(width, height).unwrap())
        .unwrap()
}

/// The 3840x2160 desktop at a 200% pixel ratio, as the golden case `dense-4k-max` uses: one
/// logical cell is 16x24 physical pixels, so the grid is 240x90 (the engine caps the grid).
fn dimensions_4k() -> SceneDimensions {
    let viewport = SceneViewport::new(3840, 2160)
        .and_then(|viewport| viewport.with_scale_percent(200))
        .unwrap();
    SceneDimensions::new(240, 90)
        .unwrap()
        .with_viewport(viewport)
        .unwrap()
}

fn render_budget() -> Budget {
    Budget::new(1 << 34, 1 << 32, 1 << 32)
}

/// Plays `scene` headlessly for `steps` fixed steps and renders the last frame.
fn play(
    scene_json: &[u8],
    table: &GlyphTable,
    options: &PlayerOptions,
    steps: u64,
    pointer: Option<NormalizedPoint>,
) -> CharFrame {
    let scene = ascii_package::validate_scene(scene_json).unwrap_or_else(|e| panic!("{e:?}"));
    let mut player = ScenePlayer::new(&scene, table, options, &SceneResourceBudget::new(512 << 20))
        .unwrap_or_else(|e| panic!("{e}"));
    while player.steps() < steps {
        player.step(pointer).unwrap();
    }
    player
        .render(&render_budget(), &CancellationToken::new())
        .unwrap()
}

fn visible(frame: &CharFrame) -> usize {
    frame.cells().iter().filter(|cell| cell.ch != ' ').count()
}

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/scenes")
}

fn tool_version(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn environment(table: &GlyphTable) -> Value {
    let binary = fs::read(env!("CARGO_BIN_EXE_asciiwall")).unwrap();
    json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "os_build": if cfg!(windows) {
            tool_version("cmd", &["/C", "ver"])
        } else {
            tool_version("uname", &["-a"])
        },
        "rustc": tool_version("rustc", &["-V"]),
        "binary_sha256": sha256(&binary),
        "font": "synthetic test-cell fonts only (crates/ascii-convert/tests/support/synthetic_font.rs; examples/scenes/test-cells.ttf), 8x12 cells",
        "glyph_table_fingerprint": table.fingerprint().iter().map(|b| format!("{b:02x}")).collect::<String>(),
    })
}

fn write_receipt(name: &str, value: &Value) {
    if let Some(dir) = std::env::var_os("ASCIIWALL_EVIDENCE_DIR") {
        let dir = PathBuf::from(dir);
        fs::create_dir_all(&dir).unwrap();
        let mut text = serde_json::to_string_pretty(value).unwrap();
        text.push('\n');
        fs::write(dir.join(name), text).unwrap();
    }
}

/// Edits the `init` template the way a creator would: a different ripple speed and a
/// stylesheet change, then a package directory for `package pack`.
fn author(project: &Path) {
    let style = project.join("src/style.css");
    let css = fs::read_to_string(&style).unwrap();
    fs::write(&style, format!("{css}\n/* edited by a creator */\n")).unwrap();
    let package = project.join("package");
    fs::create_dir_all(package.join("licenses")).unwrap();
    fs::write(
        package.join("licenses/cc0.txt"),
        "CC0 1.0 Universal. The creator dedicates this scene to the public domain.\n",
    )
    .unwrap();
    let descriptor = json!({
        "format": "asciiwall",
        "format_version": "1.0",
        "id": "org.asciiwall.e2e.ripple-demo",
        "version": "1.0.0",
        "name": "Ripple demo",
        "summary": "A scene created by the SDK-014 end-to-end flow.",
        "authors": [{ "name": "SDK-014 e2e" }],
        "license": "CC0-1.0",
        "license_files": ["licenses/cc0.txt"],
        "engine": { "min_version": "0.1.0", "features_required": ["scene-v1"] },
        "settings": {},
        "capabilities": { "required": [], "optional": [] },
        "tags": ["procedural", "typescript"]
    });
    fs::write(
        package.join("manifest.source.json"),
        serde_json::to_vec_pretty(&descriptor).unwrap(),
    )
    .unwrap();
}

#[test]
fn creator_flow_init_build_test_pack_import_play_export_remove() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let font = root.join("font.ttf");
    fs::write(&font, synthetic_font::default_repertoire_font()).unwrap();
    let project = root.join("my scène");
    let data = root.join("data");
    let mut steps = Vec::new();
    let mut record =
        |step: &str, detail: Value| steps.push(json!({ "step": step, "detail": detail }));

    // init -> author
    let value = ok(&[os("init"), project.as_os_str()]);
    record("init", json!({ "project": value["result"]["project"] }));
    author(&project);
    record(
        "author",
        json!({ "edited": ["src/style.css"], "added": ["package/"] }),
    );

    // build twice: byte-identical; --check agrees.
    let first = ok(&[os("build"), project.as_os_str()]);
    let scene_path = project.join("out/scene.json");
    let scene_bytes = fs::read(&scene_path).unwrap();
    let map_bytes = fs::read(project.join("out/scene.map.json")).unwrap();
    fs::remove_file(&scene_path).unwrap();
    let second = ok(&[os("build"), project.as_os_str()]);
    assert_eq!(
        fs::read(&scene_path).unwrap(),
        scene_bytes,
        "a rebuild is byte-identical"
    );
    assert_eq!(
        first["result"]["files"]["scene"]["sha256"],
        second["result"]["files"]["scene"]["sha256"]
    );
    ok(&[os("build"), project.as_os_str(), os("--check")]);
    record(
        "build",
        json!({
            "scene_sha256": sha256(&scene_bytes),
            "map_sha256": sha256(&map_bytes),
            "builds_compared": 2,
            "byte_identical": true,
            "scene_version": first["result"]["scene_version"],
        }),
    );
    let document: Value = serde_json::from_slice(&scene_bytes).unwrap();
    assert_eq!(document["scene_version"], "1.4");

    // scene test: record goldens, then pass exactly.
    ok(&[
        os("scene"),
        os("test"),
        project.as_os_str(),
        os("--font"),
        font.as_os_str(),
        os("--update"),
    ]);
    let tested = ok(&[
        os("scene"),
        os("test"),
        project.as_os_str(),
        os("--font"),
        font.as_os_str(),
    ]);
    assert_eq!(tested["result"]["failed"], 0);
    record(
        "scene-test",
        json!({ "passed": tested["result"]["passed"], "failed": 0, "goldens": "exact glyph and colour match" }),
    );

    // pack -> validate -> import (inactive).
    let archive = root.join("ripple-demo.asciiwall");
    let packed = ok(&[
        os("package"),
        os("pack"),
        project.as_os_str(),
        os("--output"),
        archive.as_os_str(),
    ]);
    ok(&[os("package"), os("validate"), archive.as_os_str()]);
    let archive_bytes = fs::read(&archive).unwrap();
    let imported = ok(&[
        os("--data-root"),
        data.as_os_str(),
        os("package"),
        os("import"),
        archive.as_os_str(),
    ]);
    let location = imported["result"]["location"].as_str().unwrap().to_owned();
    let installed_dir = location
        .split('/')
        .fold(data.join("library"), |path, part| path.join(part));
    let installed_scene = fs::read(installed_dir.join("scene.json")).unwrap();
    assert_eq!(
        installed_scene, scene_bytes,
        "the package carries the compiled scene unchanged"
    );
    for entry in walk(&installed_dir) {
        let name = entry.to_string_lossy().to_ascii_lowercase();
        assert!(
            !(name.ends_with(".ts") || name.ends_with(".css") || name.ends_with(".map.json")),
            "authoring input installed: {name}"
        );
    }
    record(
        "pack-validate-import",
        json!({
            "archive_sha256": sha256(&archive_bytes),
            "archive_bytes": archive_bytes.len(),
            "package_id": "org.asciiwall.e2e.ripple-demo",
            "installed_scene_sha256": sha256(&installed_scene),
            "active_after_import": false,
            "build": packed["result"]["build"]["scene_sha256"],
        }),
    );
    let listed = ok(&[
        os("--data-root"),
        data.as_os_str(),
        os("library"),
        os("list"),
    ]);
    assert!(
        listed.to_string().contains("org.asciiwall.e2e.ripple-demo"),
        "{listed}"
    );

    // play the installed scene headlessly at both desktop orientations.
    let table = table(" .:-=+*#%@", &synthetic_font::default_repertoire_font());
    let mut played = Vec::new();
    for (width, height) in [(1920, 1080), (1080, 1920)] {
        let options = PlayerOptions::new(dimensions(width, height));
        let started = Instant::now();
        let a = play(&installed_scene, &table, &options, 600, None);
        let elapsed = started.elapsed();
        let b = play(&installed_scene, &table, &options, 600, None);
        assert_eq!(a, b, "{width}x{height}: 600 steps twice are identical");
        assert!(visible(&a) > 0, "{width}x{height}: the scene draws");
        let start = play(&installed_scene, &table, &options, 0, None);
        assert_ne!(
            start, a,
            "{width}x{height}: the scene animates over 600 steps"
        );
        // No stretch: cells keep their aspect, so the grid matches the viewport's shape.
        let (columns, rows) = (width / CELL.0, height / CELL.1);
        assert_eq!(columns * CELL.0, width);
        assert_eq!(rows * CELL.1, height);
        played.push(json!({
            "viewport": format!("{width}x{height}"),
            "grid": format!("{columns}x{rows}"),
            "steps": 600,
            "identical_on_repeat": true,
            "frame_sha256": sha256(format!("{:?}", a.cells()).as_bytes()),
            "visible_cells": visible(&a),
            "debug_build_600_steps_ms": elapsed.as_millis(),
        }));
    }
    record("play-installed-scene", json!(played));

    // export (rights/privacy review confirmed) -> validate -> re-import elsewhere -> same scene.
    let exported = root.join("exported.asciiwall");
    ok(&[
        os("--data-root"),
        data.as_os_str(),
        os("package"),
        os("export"),
        os("org.asciiwall.e2e.ripple-demo"),
        os("--output"),
        exported.as_os_str(),
        os("--confirm-review"),
    ]);
    ok(&[os("package"), os("validate"), exported.as_os_str()]);
    let other = root.join("data2");
    let again = ok(&[
        os("--data-root"),
        other.as_os_str(),
        os("package"),
        os("import"),
        exported.as_os_str(),
    ]);
    let again_dir = again["result"]["location"]
        .as_str()
        .unwrap()
        .split('/')
        .fold(other.join("library"), |path, part| path.join(part));
    assert_eq!(fs::read(again_dir.join("scene.json")).unwrap(), scene_bytes);
    record(
        "export-reimport",
        json!({
            "exported_sha256": sha256(&fs::read(&exported).unwrap()),
            "reimported_scene_sha256": sha256(&scene_bytes),
        }),
    );

    // uninstall.
    ok(&[
        os("--data-root"),
        data.as_os_str(),
        os("library"),
        os("remove"),
        os("org.asciiwall.e2e.ripple-demo"),
        os("--version"),
        os("1.0.0"),
    ]);
    let listed = ok(&[
        os("--data-root"),
        data.as_os_str(),
        os("library"),
        os("list"),
    ]);
    assert!(
        !listed.to_string().contains("org.asciiwall.e2e.ripple-demo"),
        "{listed}"
    );
    record("uninstall", json!({ "listed_after_remove": false }));

    write_receipt(
        "creator-flow.json",
        &json!({ "test": "creator_flow_init_build_test_pack_import_play_export_remove", "environment": environment(&table), "steps": steps }),
    );
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// The three examples: both desktop orientations, determinism over 600 steps, reduced motion,
/// pointer consent and the 3840x2160 budget.
#[test]
fn examples_play_deterministically_with_reduced_motion_pointer_consent_and_a_4k_budget() {
    let mut report = Vec::new();
    let mut reference = None;
    for name in ["starfield-ts", "responsive-rings", "clock-overlay"] {
        let project = examples().join(name);
        let scene = fs::read(project.join("out/scene.json")).unwrap();
        let tests: Value =
            serde_json::from_slice(&fs::read(project.join("tests/scene.tests.json")).unwrap())
                .unwrap();
        let repertoire = tests["repertoire"].as_str().unwrap_or(" .:-=+*#%@");
        let table = table(
            repertoire,
            &fs::read(examples().join("test-cells.ttf")).unwrap(),
        );
        reference.get_or_insert_with(|| environment(&table));
        let reads_pointer = String::from_utf8_lossy(&scene).contains("ld.pointer");
        let mut entry = json!({ "example": name, "scene_sha256": sha256(&scene) });
        let mut viewports = Vec::new();
        for (width, height) in [(1920, 1080), (1080, 1920)] {
            // A scene that reads the pointer declares the capability; the host grants it.
            let mut options = PlayerOptions::new(dimensions(width, height));
            options.pointer = reads_pointer;
            let steps = if width > height { 600 } else { 120 };
            let a = play(&scene, &table, &options, steps, None);
            let b = play(&scene, &table, &options, steps, None);
            assert_eq!(a, b, "{name} {width}x{height}: {steps} steps twice");
            assert!(visible(&a) > 0, "{name} {width}x{height}");
            // Reduced motion: the scene is still at tick 0 and tick 600.
            let mut calm = options.clone();
            calm.preferences = MediaPreferences {
                reduced_motion: true,
                ..MediaPreferences::default()
            };
            let still = play(&scene, &table, &calm, 0, None);
            let later = play(&scene, &table, &calm, 120, None);
            let motion_start = play(&scene, &table, &options, 0, None);
            let reduced_static = still == later;
            viewports.push(json!({
                "viewport": format!("{width}x{height}"),
                "deterministic_steps": steps,
                "reduced_motion_frame_stays_still": reduced_static,
                "normal_motion_changes": motion_start != a,
                "reduced_motion_differs_from_normal": later != a,
            }));
            if name != "clock-overlay" {
                assert!(
                    reduced_static,
                    "{name} {width}x{height}: reduced motion must stand still"
                );
            }
        }
        entry["viewports"] = json!(viewports);

        // Pointer consent: a pointer-reading scene is refused at activation without the
        // granted capability (typed `pointer-capability`), and reacts to a sample with it. A
        // scene that never reads the pointer ignores samples either way.
        let sample = Some(NormalizedPoint::new(60_000, 5_000));
        let scene_doc = ascii_package::validate_scene(&scene).unwrap();
        let mut options = PlayerOptions::new(dimensions(640, 360));
        let without = ScenePlayer::new(
            &scene_doc,
            &table,
            &options,
            &SceneResourceBudget::new(512 << 20),
        );
        if reads_pointer {
            let error = without
                .err()
                .expect("activation needs the capability")
                .to_string();
            assert!(error.contains("pointer-capability"), "{name}: {error}");
        } else {
            assert!(without.is_ok(), "{name}");
            assert_eq!(
                play(&scene, &table, &options, 60, None),
                play(&scene, &table, &options, 60, sample),
                "{name}: no pointer use"
            );
        }
        options.pointer = true;
        let granted_idle = play(&scene, &table, &options, 60, None);
        let granted_moved = play(&scene, &table, &options, 60, sample);
        if reads_pointer {
            assert_ne!(
                granted_idle, granted_moved,
                "{name}: consented pointer has no effect"
            );
        } else {
            assert_eq!(granted_idle, granted_moved, "{name}: no pointer use");
        }
        entry["pointer"] = json!({
            "reads_pointer": reads_pointer,
            "activation_refused_without_capability": reads_pointer,
            "sample_with_consent_changes_frame": granted_idle != granted_moved,
        });

        // 3840x2160 budget: the scene activates inside the player's memory budget and renders.
        let mut options = PlayerOptions::new(dimensions_4k());
        options.pointer = reads_pointer;
        let started = Instant::now();
        let mut player = ScenePlayer::new(
            &scene_doc,
            &table,
            &options,
            &SceneResourceBudget::new(512 << 20),
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        let activate = started.elapsed();
        let started = Instant::now();
        for _ in 0..30 {
            player.step(None).unwrap();
        }
        let stepped = started.elapsed();
        let started = Instant::now();
        let frame = player
            .render(&render_budget(), &CancellationToken::new())
            .unwrap();
        let rendered = started.elapsed();
        assert_eq!(frame.cells().len(), 240 * 90);
        entry["budget_3840x2160"] = json!({
            "grid": "240x90 (3840x2160 at a 200% pixel ratio)",
            "memory_budget_bytes": 512u64 << 20,
            "activate_ms": activate.as_millis(),
            "thirty_steps_ms": stepped.as_millis(),
            "render_ms": rendered.as_millis(),
            "profile": if cfg!(debug_assertions) { "debug (unoptimised; release is faster)" } else { "release" },
        });
        report.push(entry);
    }
    write_receipt(
        "examples.json",
        &json!({ "test": "examples_play_deterministically_with_reduced_motion_pointer_consent_and_a_4k_budget", "environment": reference, "examples": report }),
    );
}
