//! SDK-010: packages whose source is a compiled TypeScript + CSS scene (scene 1.4).
//!
//! The package is assembled from the checked-in starfield port
//! (`examples/scenes/starfield-ts`): its compiled `out/scene.json` (kept identical to a fresh
//! build by `cargo test -p ascii-author --test examples`) and the files of its `package/`
//! directory. Imports go through the real library import (`ascii_library::Library`) with the
//! PKG-007 restricted resource worker process validating the preview and fallback images, so
//! this covers the round trip the CLI's `package pack` and `package import` perform, the
//! program verifier and budget preflight in import staging, the refusal of authoring inputs
//! (TypeScript, CSS, source maps) in archives, and the `feature-unknown` fallback path.

#[path = "common/zipbuild.rs"]
mod zipbuild;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ascii_library::{InstallOptions, Library, LibraryImportError};
use ascii_package::{
    AssetInventory, CancelToken, DeviceBudgets, ErrorKind, FallbackConsent, FallbackDecision,
    FallbackLabel, FormatSupport, HostProfile, ImportErrorCode, ImportOptions, InventoryEntry,
    LibraryRoot, PackageFacts, ProcessResourceWorker, ProcessWorkerConfig, SCENE_PROGRAM_FEATURE,
    SemVer, Trust, decide_fallback, evaluate_compatibility, validate_manifest, validate_scene,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zipbuild::{Rec, build};

fn example(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/scenes/starfield-ts")
        .join(relative)
}

fn read(relative: &str) -> Vec<u8> {
    fs::read(example(relative)).unwrap_or_else(|error| panic!("{relative}: {error}"))
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn stored(name: &str, data: &[u8]) -> Rec {
    let mut record = Rec::file(name, data);
    record.crc = crc32fast::hash(data);
    record
}

/// One packaged file: path, media type and bytes.
type File = (String, &'static str, Vec<u8>);

/// The compiled scene plus the project's package directory, as `package pack` stages them.
fn starfield_files(scene: Vec<u8>) -> Vec<File> {
    vec![
        ("scene.json".into(), "application/json", scene),
        (
            "previews/still.png".into(),
            "image/png",
            read("package/previews/still.png"),
        ),
        (
            "fallback.png".into(),
            "image/png",
            read("package/fallback.png"),
        ),
        (
            "licenses/mit.txt".into(),
            "text/plain",
            read("package/licenses/mit.txt"),
        ),
    ]
}

/// The project's `manifest.source.json` completed as `package pack` completes it: the
/// compiled scene as the source, `scene-program-v1` required, the pointer optional and the
/// real inventory.
fn manifest(files: &[File], features: &[&str]) -> Value {
    let mut manifest: Value =
        serde_json::from_slice(&read("package/manifest.source.json")).unwrap();
    manifest["source"] = json!({ "kind": "scene", "path": "scene.json" });
    manifest["engine"]["features_required"] = json!(features);
    manifest["capabilities"]["optional"] = json!(["pointer-position"]);
    manifest["assets"] = Value::Array(
        files
            .iter()
            .map(|(path, media_type, bytes)| {
                json!({
                    "path": path, "media_type": media_type, "sha256": sha(bytes),
                    "size": bytes.len(), "license": "MIT",
                })
            })
            .collect(),
    );
    manifest
}

fn archive(manifest: &Value, files: &[File]) -> Vec<u8> {
    let mut records = vec![stored(
        "manifest.json",
        &serde_json::to_vec_pretty(manifest).unwrap(),
    )];
    records.extend(files.iter().map(|(path, _, bytes)| stored(path, bytes)));
    build(&records)
}

fn starfield_archive(scene: Vec<u8>) -> Vec<u8> {
    let files = starfield_files(scene);
    archive(
        &manifest(&files, &["scene-v1", SCENE_PROGRAM_FEATURE]),
        &files,
    )
}

fn compiled_scene() -> Vec<u8> {
    read("out/scene.json")
}

fn scratch(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("sdk010-{tag}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Import options that validate every image in the PKG-007 restricted worker process.
fn worker_options() -> ImportOptions {
    ImportOptions {
        worker: Arc::new(ProcessResourceWorker::new(ProcessWorkerConfig::new(env!(
            "CARGO_BIN_EXE_ascii-resource-worker"
        )))),
        ..ImportOptions::default()
    }
}

fn import(
    library: &mut Library,
    bytes: &[u8],
) -> Result<ascii_library::LibraryImport, LibraryImportError> {
    library.import_archive(
        &mut Cursor::new(bytes),
        &CancelToken::new(),
        &worker_options(),
        &InstallOptions::default(),
    )
}

fn rejected(
    result: Result<ascii_library::LibraryImport, LibraryImportError>,
) -> ascii_package::ImportError {
    match result {
        Err(LibraryImportError::Import(error)) => error,
        Err(other) => panic!("expected an import rejection, got {other:?}"),
        Ok(import) => panic!(
            "expected a rejection, installed {:?}",
            import.receipt.metadata
        ),
    }
}

/// Every file under `dir` with its digest, to prove a rejected import changed nothing.
fn tree(dir: &Path) -> BTreeMap<PathBuf, String> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.insert(path.clone(), sha(&fs::read(&path).unwrap_or_default()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, &mut out);
    out
}

/// Replaces the first op of program `id` that matches `from` with `to`, keeping the document
/// canonical enough to decode (a hand edit of an otherwise valid package).
fn tamper(scene: &[u8], id: &str, edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut document: Value = serde_json::from_slice(scene).unwrap();
    let program = document["programs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|program| program["id"] == id)
        .unwrap_or_else(|| panic!("no program {id}"));
    edit(program);
    let mut bytes = serde_json::to_vec_pretty(&document).unwrap();
    bytes.push(b'\n');
    bytes
}

fn host(features: &[&str]) -> HostProfile {
    HostProfile {
        app_version: SemVer::parse("1.4.0").unwrap(),
        package_formats: vec![FormatSupport {
            major: 1,
            max_minor: 0,
        }],
        scene_versions: vec![FormatSupport {
            major: 1,
            max_minor: 4,
        }],
        clip_binary_versions: vec![],
        catalog_schema_version: 1,
        config_version: 1,
        ipc_version: 1,
        features: features.iter().map(|f| (*f).to_owned()).collect(),
        codecs: BTreeSet::new(),
        builtin_fonts: BTreeSet::from(["system-mono".to_owned()]),
        package_font_supported: false,
        budgets: DeviceBudgets {
            max_total_asset_bytes: 1 << 30,
            max_grid_columns: 1_024,
        },
        capabilities: BTreeMap::new(),
        preview_only_on_missing_interaction: false,
    }
}

#[test]
fn starfield_package_round_trips_through_validation_and_library_import() {
    let scene = compiled_scene();
    let files = starfield_files(scene.clone());
    let manifest_value = manifest(&files, &["scene-v1", SCENE_PROGRAM_FEATURE]);

    // Static validation: manifest against the inventory, then the scene 1.4 document with
    // its programs verified and preflighted.
    let inventory = AssetInventory {
        assets: files
            .iter()
            .map(|(path, _, bytes)| {
                (
                    path.clone(),
                    InventoryEntry {
                        size: bytes.len() as u64,
                        sha256: sha(bytes),
                    },
                )
            })
            .collect(),
        ..AssetInventory::default()
    };
    validate_manifest(&serde_json::to_vec(&manifest_value).unwrap(), &inventory).unwrap();
    let parsed = validate_scene(&scene).unwrap();
    let program = parsed.program.as_deref().expect("scene 1.4 programs");
    let ids: Vec<&str> = program.programs().iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["stars-spawn", "stars-update", "stars-draw"]);

    // The library import: private staging, the restricted resource worker for both images,
    // the verifier and preflight, one atomic commit.
    let dir = scratch("round-trip");
    let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
    let bytes = archive(&manifest_value, &files);
    let imported = import(&mut library, &bytes).expect("the starfield package imports");
    let receipt = &imported.receipt;
    assert_eq!(receipt.metadata.id, "org.asciiwall.examples.starfield-ts");
    assert_eq!(receipt.metadata.version, "1.0.0");
    assert!(receipt.worker_calls >= 2, "{receipt:?}");
    assert!(
        receipt.phase_trace.iter().any(|phase| phase == "commit"),
        "{receipt:?}"
    );
    let installed: Vec<&str> = receipt.files.iter().map(|f| f.path.as_str()).collect();
    for path in ["scene.json", "previews/still.png", "fallback.png"] {
        assert!(installed.contains(&path), "{installed:?}");
    }
    assert!(
        installed
            .iter()
            .all(|path| ascii_package::authoring_input_reason(path).is_none()),
        "{installed:?}"
    );
    // The installed scene is the packed one, byte for byte.
    let stored = receipt
        .files
        .iter()
        .find(|file| file.path == "scene.json")
        .unwrap();
    assert_eq!(stored.sha256, sha(&scene));

    // Importing the same archive again is idempotent.
    let again = import(&mut library, &bytes).expect("re-import");
    assert_eq!(again.receipt.archive_sha256, receipt.archive_sha256);
}

#[test]
fn a_hand_tampered_program_is_rejected_at_import_naming_the_program() {
    let scene = compiled_scene();
    // Op 0 of the update program loads the pointer button into register 4 (a boolean); a
    // hand-inserted `add.fx` reading it decodes fine but fails the verifier's type check.
    let tampered = tamper(&scene, "stars-update", |program| {
        let ops = program["ops"].as_array_mut().unwrap();
        assert_eq!(ops[0], json!(["ld.pointer", 4, "down"]));
        ops.insert(1, json!(["add.fx", 11, 4, 4]));
    });
    let error = validate_scene(&tampered).expect_err("the verifier rejects the program");
    assert_eq!(error.kind, ErrorKind::ProgramRejected, "{error:?}");
    assert!(error.location.starts_with("/programs/1/ops/"), "{error:?}");
    assert!(
        error.message.contains("program `stars-update`")
            && error.message.ends_with("(type-mismatch)"),
        "{error:?}"
    );

    let dir = scratch("tampered");
    let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
    let before = tree(&dir);
    let error = rejected(import(&mut library, &starfield_archive(tampered)));
    assert_eq!(error.code, ImportErrorCode::Program, "{error:?}");
    assert_eq!(error.code.as_str(), "import.program");
    assert!(error.message.contains("stars-update"), "{error:?}");
    assert!(error.location.starts_with("/programs/1/ops/"), "{error:?}");
    assert!(error.action.contains("current wallpaper is unchanged"));
    assert!(library.entries().is_empty());
    assert_eq!(
        tree(&dir),
        before,
        "a rejected import must not change the library"
    );

    // The untampered package still imports into the same library afterwards.
    import(&mut library, &starfield_archive(compiled_scene())).unwrap();
}

#[test]
fn programs_over_the_import_budget_are_rejected_before_activation() {
    // The pool capacity stays at 20,000 while the update program grows past what the scene
    // budget allows for that pool: a hand edit the compiler would never emit.
    let tampered = tamper(&compiled_scene(), "stars-update", |program| {
        // Repeating an existing fixed-point multiply keeps every register type intact, so
        // only the cost changes.
        let ops = program["ops"].as_array_mut().unwrap();
        let at = ops
            .iter()
            .position(|op| op[0] == "mul.fx")
            .expect("the update program multiplies");
        let multiply = ops[at].clone();
        for _ in 0..2_000 {
            ops.insert(at + 1, multiply.clone());
        }
    });
    let error = validate_scene(&tampered).expect_err("over budget");
    assert_eq!(error.kind, ErrorKind::ProgramRejected, "{error:?}");
    let dir = scratch("budget");
    let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
    let error = rejected(import(&mut library, &starfield_archive(tampered)));
    assert_eq!(error.code, ImportErrorCode::Program, "{error:?}");
}

#[test]
fn archives_carrying_typescript_css_or_source_maps_are_rejected() {
    let scene = compiled_scene();
    let base = starfield_files(scene.clone());
    let cases: [(&str, &'static str, Vec<u8>); 5] = [
        ("src/scene.ts", "text/plain", read("src/scene.ts")),
        ("scene.ts", "text/plain", read("src/scene.ts")),
        ("style.css", "text/plain", read("src/style.css")),
        (
            "scene.map.json",
            "application/json",
            read("out/scene.map.json"),
        ),
        ("notes/readme.txt", "text/plain", b"src notes".to_vec()),
    ];
    for (path, media_type, bytes) in cases {
        let mut files = base.clone();
        files.push((path.to_owned(), media_type, bytes));
        let manifest_value = manifest(&files, &["scene-v1", SCENE_PROGRAM_FEATURE]);
        let inventory = AssetInventory {
            assets: files
                .iter()
                .map(|(path, _, bytes)| {
                    (
                        path.clone(),
                        InventoryEntry {
                            size: bytes.len() as u64,
                            sha256: sha(bytes),
                        },
                    )
                })
                .collect(),
            ..AssetInventory::default()
        };
        let result = validate_manifest(&serde_json::to_vec(&manifest_value).unwrap(), &inventory);
        let dir = scratch(&format!("input-{}", path.replace(['/', '.'], "-")));
        let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
        let imported = import(&mut library, &archive(&manifest_value, &files));
        if path == "notes/readme.txt" {
            // A control: ordinary text beside the scene is fine.
            result.unwrap();
            imported.unwrap();
            continue;
        }
        let error = result.expect_err(path);
        assert_eq!(error.kind, ErrorKind::Semantic, "{path}: {error:?}");
        assert!(error.location.ends_with("].path"), "{path}: {error:?}");
        assert!(error.message.contains("build input"), "{path}: {error:?}");
        let error = rejected(imported);
        assert_eq!(error.code, ImportErrorCode::Manifest, "{path}: {error:?}");
        assert!(library.entries().is_empty());
    }

    // A source map renamed to an innocent `.json` passes the name checks but not the content
    // check in import staging.
    let mut files = base;
    files.push((
        "data/extra.json".into(),
        "application/json",
        read("out/scene.map.json"),
    ));
    let manifest_value = manifest(&files, &["scene-v1", SCENE_PROGRAM_FEATURE]);
    let dir = scratch("renamed-map");
    let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
    let error = rejected(import(&mut library, &archive(&manifest_value, &files)));
    assert_eq!(error.code, ImportErrorCode::Resources, "{error:?}");
    assert!(library.entries().is_empty());
}

#[test]
fn a_program_scene_must_declare_scene_program_v1() {
    let files = starfield_files(compiled_scene());
    let manifest_value = manifest(&files, &["scene-v1"]);
    let dir = scratch("undeclared");
    let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
    let error = rejected(import(&mut library, &archive(&manifest_value, &files)));
    assert_eq!(error.code, ImportErrorCode::Scene, "{error:?}");
    assert!(
        error.message.contains("undeclared engine feature"),
        "{error:?}"
    );
}

#[test]
fn programs_referencing_a_missing_parameter_are_rejected() {
    let tampered = tamper(&compiled_scene(), "stars-update", |program| {
        for op in program["ops"].as_array_mut().unwrap() {
            if op[0] == "ld.param" {
                op[2] = json!("warp-factor");
                break;
            }
        }
    });
    let error = validate_scene(&tampered).expect_err("unknown parameter");
    assert!(error.location.starts_with("/programs/1/ops/"), "{error:?}");
    let dir = scratch("missing-param");
    let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
    rejected(import(&mut library, &starfield_archive(tampered)));
    assert!(library.entries().is_empty());
}

#[test]
fn a_feature_declared_without_programs_is_honoured_by_compatibility() {
    // A package may declare `scene-program-v1` for a scene with no programs; the scene still
    // imports, and a host without the feature still refuses live activation.
    let scene = serde_json::to_vec(&json!({
        "scene_version": "1.0", "seed": 1,
        "nodes": [{ "id": "sky", "kind": "starfield",
                    "params": { "count": 500, "speed": 0.5, "depth": 20, "color": "#d8e8ffff" } }],
        "edges": [], "output": "sky", "controls": []
    }))
    .unwrap();
    let mut files = starfield_files(scene.clone());
    files.retain(|(path, _, _)| path != "scene.json");
    files.insert(0, ("scene.json".into(), "application/json", scene.clone()));
    let mut manifest_value = manifest(&files, &["scene-v1", SCENE_PROGRAM_FEATURE]);
    manifest_value["capabilities"]["optional"] = json!([]);
    let dir = scratch("declared-only");
    let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
    import(&mut library, &archive(&manifest_value, &files)).expect("valid");
    let manifest: ascii_package::Manifest = serde_json::from_value(manifest_value).unwrap();
    let validated = validate_scene(&scene).unwrap();
    assert!(validated.program.is_none());
    let facts = PackageFacts::from_manifest(&manifest, Some(&validated), &"ab".repeat(32));
    let report = evaluate_compatibility(&facts, &host(&["scene-v1"]), Trust::Unverified);
    assert_eq!(report.reason_codes(), ["feature-unknown"]);
    let full = host(&["scene-v1", SCENE_PROGRAM_FEATURE]);
    assert!(evaluate_compatibility(&facts, &full, Trust::Unverified).can_apply());
}

#[test]
fn hosts_without_scene_program_v1_report_feature_unknown_and_offer_the_fallback() {
    let scene_bytes = compiled_scene();
    let files = starfield_files(scene_bytes.clone());
    let manifest_value = manifest(&files, &["scene-v1", SCENE_PROGRAM_FEATURE]);
    let manifest: ascii_package::Manifest = serde_json::from_value(manifest_value).unwrap();
    let scene = validate_scene(&scene_bytes).unwrap();
    let mut facts = PackageFacts::from_manifest(&manifest, Some(&scene), &"cd".repeat(32));
    assert!(facts.implied_features.contains(SCENE_PROGRAM_FEATURE));
    assert_eq!(facts.fallback_path.as_deref(), Some("fallback.png"));
    // The import's resource worker decoded the fallback (the round-trip test proves it).
    facts.fallback_validated = true;

    // A current host activates the scene live and never offers the static image.
    let live = evaluate_compatibility(
        &facts,
        &host(&["scene-v1", SCENE_PROGRAM_FEATURE]),
        Trust::Unverified,
    );
    assert!(live.can_apply(), "{live:?}");
    assert_eq!(
        decide_fallback(&facts, &live, FallbackConsent::Given),
        FallbackDecision::NotOffered
    );

    // An older host: no live activation (the current wallpaper is kept), `feature-unknown`,
    // and the package fallback image, shown only with consent and labelled as not live.
    let old = evaluate_compatibility(&facts, &host(&["scene-v1"]), Trust::Unverified);
    assert!(!old.can_apply());
    assert_eq!(old.reason_codes(), ["feature-unknown"]);
    assert_eq!(
        decide_fallback(&facts, &old, FallbackConsent::NotGiven),
        FallbackDecision::ConsentRequired {
            path: "fallback.png".into()
        }
    );
    assert_eq!(
        decide_fallback(&facts, &old, FallbackConsent::Given),
        FallbackDecision::ShowStatic {
            path: "fallback.png".into(),
            label: FallbackLabel::StaticFallbackNotLive,
        }
    );
}

// ---------------------------------------------------------------------------------------------
// SDK-014: hand-crafted malicious scene.json fixtures through the real import
// ---------------------------------------------------------------------------------------------

/// A named whole-document edit.
type Mutation = (&'static str, fn(&mut Value));

/// A scene document with `edit` applied to the whole tree (the other helpers edit a program).
fn tamper_document(scene: &[u8], edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut document: Value = serde_json::from_slice(scene).unwrap();
    edit(&mut document);
    let mut bytes = serde_json::to_vec_pretty(&document).unwrap();
    bytes.push(b'\n');
    bytes
}

/// Imports `scene` as the starfield package into a fresh library and asserts the typed
/// rejection, that nothing was installed and that the library directory is unchanged.
fn assert_rejected_without_partial_activation(
    tag: &str,
    scene: Vec<u8>,
    archive_bytes: Option<Vec<u8>>,
) -> ascii_package::ImportError {
    let dir = scratch(tag);
    let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
    let before = tree(&dir);
    let bytes = archive_bytes.unwrap_or_else(|| starfield_archive(scene));
    let error = rejected(import(&mut library, &bytes));
    assert!(
        library.entries().is_empty(),
        "{tag}: a rejected import installed an entry"
    );
    assert_eq!(
        tree(&dir),
        before,
        "{tag}: a rejected import must not change the library"
    );
    assert!(
        !error.code.as_str().is_empty() && !error.message.is_empty(),
        "{tag}: {error:?}"
    );
    // The clean package still imports into the same library afterwards.
    import(&mut library, &starfield_archive(compiled_scene())).unwrap();
    error
}

#[test]
fn smuggled_executable_fields_are_rejected_at_import_with_typed_errors() {
    // SEC-007: no source text, script, shader or command field may ride along, at any level.
    let cases: [Mutation; 5] = [
        ("script-top", |d| {
            d["script"] = json!("fetch('http://evil')")
        }),
        ("js-program", |d| {
            d["programs"][0]["js"] = json!("process.exit(1)");
        }),
        ("wgsl-node", |d| {
            d["nodes"][0]["wgsl"] = json!("@compute fn main() {}");
        }),
        ("command-top", |d| d["command"] = json!("cmd /c calc")),
        ("source-text", |d| {
            d["authoring"]["source"] = json!("export default defineScene()");
        }),
    ];
    for (tag, edit) in cases {
        let tampered = tamper_document(&compiled_scene(), edit);
        assert!(
            validate_scene(&tampered).is_err(),
            "{tag}: validation accepted a smuggled field"
        );
        let error = assert_rejected_without_partial_activation(tag, tampered, None);
        assert!(
            error.code.as_str().starts_with("import."),
            "{tag}: {error:?}"
        );
    }
}

#[test]
fn type_confused_and_out_of_range_documents_are_rejected_at_import() {
    let cases: [Mutation; 6] = [
        ("seed-string", |d| d["seed"] = json!("not a number")),
        ("version-future", |d| d["scene_version"] = json!("9.9")),
        ("output-wrong-type", |d| d["output"] = json!(7)),
        ("programs-object", |d| d["programs"] = json!({ "a": 1 })),
        ("reg-out-of-range", |d| {
            let ops = d["programs"][1]["ops"].as_array_mut().unwrap();
            ops.insert(1, json!(["mov", 60_000, 0]));
        }),
        ("const-index", |d| {
            let ops = d["programs"][0]["ops"].as_array_mut().unwrap();
            ops.insert(0, json!(["ld.const", 0, 4_000_000]));
        }),
    ];
    for (tag, edit) in cases {
        let tampered = tamper_document(&compiled_scene(), edit);
        assert!(validate_scene(&tampered).is_err(), "{tag}: accepted");
        let error = assert_rejected_without_partial_activation(tag, tampered, None);
        assert!(
            error.code.as_str().starts_with("import."),
            "{tag}: {error:?}"
        );
    }
}

#[test]
fn a_program_reading_the_pointer_without_declaring_the_capability_cannot_activate() {
    // Capability-violating package: the scene reads the pointer but the manifest declares no
    // pointer capability. The importer is a structural gate (see package_conformance's
    // undeclared-observer row): it installs the package inactive, and the semantic validation
    // that runs before activation refuses it, so the dependency cannot be hidden.
    let files = starfield_files(compiled_scene());
    let mut manifest_json = manifest(&files, &["scene-v1", SCENE_PROGRAM_FEATURE]);
    manifest_json["capabilities"] = json!({ "required": [], "optional": [] });
    let inventory = AssetInventory {
        assets: files
            .iter()
            .map(|(path, _, bytes)| {
                (
                    path.clone(),
                    InventoryEntry {
                        size: bytes.len() as u64,
                        sha256: sha(bytes),
                    },
                )
            })
            .collect(),
        ..AssetInventory::default()
    };
    let manifest = validate_manifest(&serde_json::to_vec(&manifest_json).unwrap(), &inventory)
        .unwrap()
        .manifest;
    let scene = validate_scene(&compiled_scene()).unwrap();
    let error = ascii_package::validate_scene_capabilities(
        &scene,
        &manifest,
        &ascii_package::SceneFeeds::default(),
        &ascii_package::ScenePolicy::default(),
    )
    .expect_err("a hidden pointer dependency is refused before activation");
    assert!(
        matches!(
            error,
            ascii_package::SceneSemanticError::InvalidCapability {
                capability: ascii_package::Capability::PointerPosition,
                ..
            }
        ),
        "{error:?}"
    );
}
