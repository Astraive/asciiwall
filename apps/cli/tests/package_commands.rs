//! CLI-004: package and library subcommands over the shared package services.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use ascii_core::CancellationToken;
use ascii_runtime::catalog::{
    CancelFlag, CatalogTransport, CertificateValidation, TransportFailure, TransportRequest,
    TransportResponse,
};
use asciiwall_cli::library::{self, NetworkRequest};
use asciiwall_cli::package;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SCENE: &str = include_str!("../../../crates/ascii-package/tests/fixtures/scene.json");
const ID: &str = "org.asciiwall.examples.matrix-rain";
const ORIGIN: &str = "https://catalog.example";

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn root(&self) -> PathBuf {
        self.path("root")
    }

    /// Writes a source directory whose descriptor omits the computed inventory.
    fn source(&self, name: &str, license_text: &str) -> PathBuf {
        self.source_version(name, license_text, "1.0.0")
    }

    fn source_version(&self, name: &str, license_text: &str, version: &str) -> PathBuf {
        let source = self.path(name);
        fs::create_dir_all(source.join("licenses")).unwrap();
        fs::write(source.join("scene.json"), SCENE).unwrap();
        fs::write(source.join("licenses/example.txt"), license_text).unwrap();
        let descriptor = json!({
            "format": "asciiwall",
            "format_version": "1.0",
            "id": ID,
            "version": version,
            "name": "Matrix Rain",
            "summary": "A procedural rain scene.",
            "authors": [{ "name": "Fixture Author" }],
            "license": "CC0-1.0",
            "license_files": ["licenses/example.txt"],
            "engine": { "min_version": "0.1.0", "features_required": ["scene-v1"] },
            "source": { "kind": "scene", "path": "scene.json" },
            "settings": { "grid.columns": 240, "color.mode": "monochrome" },
            "capabilities": { "required": [], "optional": ["pointer-buttons"] },
            "tags": ["procedural", "rain"]
        });
        fs::write(
            source.join("manifest.source.json"),
            serde_json::to_vec_pretty(&descriptor).unwrap(),
        )
        .unwrap();
        source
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
        let value = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
        (output.status.code().unwrap(), value)
    }

    /// Imports an archive and returns the installed managed tree reported by the CLI.
    fn import(&self, archive: &Path) -> PathBuf {
        let (code, value) = self.run(&["package", "import", archive.to_str().unwrap()]);
        assert_eq!(code, 0, "{value}");
        let location = value["result"]["location"].as_str().unwrap();
        location
            .split('/')
            .fold(self.root().join("library"), |path, part| path.join(part))
    }

    fn pack(&self, source: &Path, name: &str) -> PathBuf {
        let archive = self.path(name);
        let (code, value) = self.run(&[
            "package",
            "pack",
            source.to_str().unwrap(),
            "--output",
            archive.to_str().unwrap(),
        ]);
        assert_eq!(code, 0, "{value}");
        archive
    }
}

fn error_code(value: &Value) -> &str {
    value["error"]["code"].as_str().unwrap_or("")
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn pack_accepts_a_descriptor_without_inventory_and_emits_real_sizes_and_hashes() {
    let env = Env::new();
    let source = env.source("src", "CC0 text\n");
    let archive = env.path("out.asciiwall");
    let (code, value) = env.run(&[
        "package",
        "pack",
        source.to_str().unwrap(),
        "--output",
        archive.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{value}");
    let assets = value["result"]["assets"].as_array().unwrap();
    // Complete final inventory: every packed file, none omitted, with real size and digest.
    let paths: Vec<_> = assets.iter().map(|a| a["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["licenses/example.txt", "scene.json"]);
    for asset in assets {
        let bytes = fs::read(source.join(asset["path"].as_str().unwrap())).unwrap();
        assert_eq!(asset["size"], bytes.len());
        assert_eq!(asset["sha256"], sha(&bytes));
    }
    // The archive is deterministic and round-trips through full validation.
    let again = env.path("again.asciiwall");
    let (code, _) = env.run(&[
        "package",
        "pack",
        source.to_str().unwrap(),
        "--output",
        again.to_str().unwrap(),
    ]);
    assert_eq!(code, 0);
    assert_eq!(fs::read(&archive).unwrap(), fs::read(&again).unwrap());
    let (code, value) = env.run(&["package", "validate", archive.to_str().unwrap()]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["valid"], true);
    assert_eq!(value["result"]["network"], false);
}

#[test]
fn pack_refuses_to_clobber_without_overwrite() {
    let env = Env::new();
    let source = env.source("src", "CC0 text\n");
    let archive = env.pack(&source, "out.asciiwall");
    let (code, value) = env.run(&[
        "package",
        "pack",
        source.to_str().unwrap(),
        "--output",
        archive.to_str().unwrap(),
    ]);
    assert_eq!(code, 2, "{value}");
}

#[test]
fn inspect_malformed_package_fails_with_stable_code_and_activates_nothing() {
    let env = Env::new();
    let bogus = env.path("bad.asciiwall");
    fs::write(&bogus, b"this is not a zip archive at all, just text").unwrap();
    let (code, value) = env.run(&["package", "inspect", bogus.to_str().unwrap()]);
    assert_eq!(code, 3, "{value}");
    assert_eq!(error_code(&value), "archive.not_zip");
    assert_eq!(value["error"]["category"], "validation");
    assert!(
        !env.root().exists(),
        "inspect must not create or modify library state"
    );
}

#[test]
fn inspect_reports_unverified_metadata_without_activation() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    let (code, value) = env.run(&["package", "inspect", archive.to_str().unwrap()]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["manifest"]["id"], ID);
    assert_eq!(value["result"]["validated"], false);
    assert_eq!(value["result"]["activated"], false);
    assert_eq!(value["result"]["network"], false);
    assert!(!env.root().exists());
}

#[test]
fn validate_detects_corrupt_entry_data() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    let mut bytes = fs::read(&archive).unwrap();
    // Corrupt one byte of the license text (a stored entry: deflate would not shrink it)
    // without touching archive structure.
    let text_at = bytes
        .windows(b"CC0 text".len())
        .rposition(|w| w == b"CC0 text")
        .unwrap();
    bytes[text_at + 2] = b'1';
    let corrupt = env.path("corrupt.asciiwall");
    fs::write(&corrupt, bytes).unwrap();
    let (code, value) = env.run(&["package", "validate", corrupt.to_str().unwrap()]);
    assert_eq!(code, 13, "{value}");
    assert_eq!(error_code(&value), "package.entry-mismatch");
}

#[test]
fn cli_and_shared_service_validation_agree() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    let (code, value) = env.run(&["package", "validate", archive.to_str().unwrap()]);
    assert_eq!(code, 0);
    // A UI importer calls the same service function the CLI does.
    let (service, plan, _file) =
        package::validate_archive(&archive, &CancellationToken::new()).unwrap();
    assert_eq!(value["result"]["id"], service.manifest.id);
    assert_eq!(value["result"]["version"], service.manifest.version);
    assert_eq!(value["result"]["assets"], service.manifest.assets.len());
    assert_eq!(value["result"]["entries"], plan.entries.len());
}

#[test]
fn import_installs_inactive_deduplicates_and_reports_conflicts() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    let a = archive.to_str().unwrap();
    let (code, value) = env.run(&["package", "import", a]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["installed"], true);
    assert_eq!(value["result"]["applied"], false);

    let (code, value) = env.run(&["package", "import", a]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["already_installed"], true);

    // Same id and version with different bytes is a conflict, never a silent replacement.
    let variant = env.pack(
        &env.source("src2", "different license text\n"),
        "variant.asciiwall",
    );
    let (code, value) = env.run(&["package", "import", variant.to_str().unwrap()]);
    assert_eq!(code, 12, "{value}");
    assert_eq!(error_code(&value), "package.identity-conflict");

    let (code, value) = env.run(&["library", "list"]);
    assert_eq!(code, 0);
    assert_eq!(value["result"]["packages"][0]["id"], ID);
    assert_eq!(value["result"]["packages"].as_array().unwrap().len(), 1);
}

fn open_shared_library(env: &Env) -> ascii_library::Library {
    let root = ascii_package::LibraryRoot::open(env.root().join("library")).unwrap();
    ascii_library::Library::open(root).unwrap()
}

/// QA-114: `package import` is routed through `ascii_library::Library::import_archive`, so the
/// installed package is the shared content-addressed tree the desktop, the index and
/// `asciiwall reset` read, not a CLI-only registry layout.
#[test]
fn cli_import_installs_through_the_shared_library_index() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    let installed = env.import(&archive);
    let archive_sha = sha(&fs::read(&archive).unwrap());

    let library = open_shared_library(&env);
    let entry = library
        .get(ID, "1.0.0")
        .expect("indexed by the shared library");
    assert_eq!(entry.archive_sha256, archive_sha);
    assert_eq!(entry.location, format!("packages/{archive_sha}"));
    assert_eq!(entry.ownership, ascii_library::Ownership::ManagedCopy);
    assert!(!library.rebuilt_on_open(), "the CLI wrote the index itself");
    library.verify_entry(ID, "1.0.0").unwrap();
    assert!(installed.join(ascii_package::RECEIPT_FILE).is_file());
    assert!(installed.join("manifest.json").is_file());
    assert!(
        !env.root().join("library").join(ID).exists(),
        "no legacy <id>/<version> registry tree is written"
    );
    assert!(
        !env.root().join("data").join("registry.json").exists(),
        "no CLI-only install registry is written"
    );
}

/// A package imported by another front end through the shared service (as the desktop does)
/// is the same installed identity for the CLI: listed, deduplicated and removable.
#[test]
fn packages_imported_by_the_shared_service_are_visible_to_the_cli() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    fs::create_dir_all(env.root().join("library")).unwrap();
    {
        let mut library = open_shared_library(&env);
        let mut file = fs::File::open(&archive).unwrap();
        let imported = library
            .import_archive(
                &mut file,
                &ascii_package::CancelToken::new(),
                &ascii_package::ImportOptions::default(),
                &ascii_library::InstallOptions::default(),
            )
            .unwrap();
        assert_eq!(
            imported.disposition,
            ascii_package::ImportDisposition::Installed
        );
    }
    let (code, value) = env.run(&["library", "list"]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["packages"][0]["id"], ID);
    assert_eq!(value["result"]["packages"][0]["name"], "Matrix Rain");

    let (code, value) = env.run(&["package", "import", archive.to_str().unwrap()]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["already_installed"], true);

    let (code, value) = env.run(&["library", "remove", ID, "--version", "1.0.0"]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["tree"], "deleted");
    assert!(open_shared_library(&env).get(ID, "1.0.0").is_none());
}

/// The shared identity rule lets other versions of one id coexist; commands that act on a
/// single installed tree then need the exact version.
#[test]
fn other_versions_coexist_and_export_requires_the_version() {
    let env = Env::new();
    let first = env.pack(&env.source("v1", "CC0 text\n"), "v1.asciiwall");
    let second = env.pack(
        &env.source_version("v2", "CC0 text\n", "1.1.0"),
        "v2.asciiwall",
    );
    env.import(&first);
    env.import(&second);
    let (code, listed) = env.run(&["library", "list"]);
    assert_eq!(code, 0, "{listed}");
    let versions: Vec<&str> = listed["result"]["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["version"].as_str().unwrap())
        .collect();
    assert_eq!(versions, ["1.0.0", "1.1.0"]);

    let out = env.path("exported.asciiwall");
    let (code, value) = env.run(&[
        "package",
        "export",
        ID,
        "--output",
        out.to_str().unwrap(),
        "--confirm-review",
    ]);
    assert_eq!(code, 2, "{value}");
    assert_eq!(error_code(&value), "package.version-required");
    assert!(!out.exists());

    let (code, value) = env.run(&[
        "package",
        "export",
        ID,
        "--version",
        "1.1.0",
        "--output",
        out.to_str().unwrap(),
        "--confirm-review",
    ]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(fs::read(&out).unwrap(), fs::read(&second).unwrap());

    let (code, value) = env.run(&["library", "remove", ID, "--version", "1.0.0"]);
    assert_eq!(code, 0, "{value}");
    let (_, listed) = env.run(&["library", "list"]);
    assert_eq!(listed["result"]["packages"].as_array().unwrap().len(), 1);
    assert_eq!(listed["result"]["packages"][0]["version"], "1.1.0");
}

#[test]
fn export_requires_confirmed_review_and_round_trips() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    let (code, _) = env.run(&["package", "import", archive.to_str().unwrap()]);
    assert_eq!(code, 0);
    let exported = env.path("exported.asciiwall");
    let out = exported.to_str().unwrap();
    let (code, value) = env.run(&["package", "export", ID, "--output", out]);
    assert_eq!(code, 5, "{value}");
    assert_eq!(error_code(&value), "package.review-required");
    assert!(!exported.exists());
    let (code, value) = env.run(&["package", "export", ID, "--output", out, "--confirm-review"]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["review"]["rights"], "passed");
    assert_eq!(fs::read(&exported).unwrap(), fs::read(&archive).unwrap());
    let (code, _) = env.run(&["package", "validate", out]);
    assert_eq!(code, 0);
}

/// VID-014: `pack` and `export` commit through `commit::export` with the shared PKG-009/PKG-010
/// packer and print a complete receipt; overwrite is explicit and leaves no staging behind.
#[test]
fn pack_and_export_commit_through_the_export_transaction_with_receipts() {
    let env = Env::new();
    let source = env.source("src", "CC0 text\n");
    let archive = env.path("out.asciiwall");
    let (code, packed) = env.run(&[
        "package",
        "pack",
        source.to_str().unwrap(),
        "--output",
        archive.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{packed}");
    let bytes = fs::read(&archive).unwrap();
    let result = &packed["result"];
    let receipt = &result["receipt"];
    assert_eq!(receipt["outcome"], "committed");
    assert_eq!(receipt["target"], "package");
    assert_eq!(receipt["output_digest_sha256"], sha(&bytes));
    assert_eq!(receipt["output_bytes"], bytes.len());
    assert_eq!(receipt["validation"]["passed"], true);
    assert_eq!(
        receipt["validation"]["reader"],
        "ascii-package import validator"
    );
    assert_eq!(receipt["replaced_existing"], false);
    assert!(
        receipt["backend"]
            .as_str()
            .unwrap()
            .starts_with("ascii-package/")
    );
    assert!(
        receipt["commit_guarantee"]
            .as_str()
            .unwrap()
            .contains("rename")
    );
    assert!(
        receipt["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("nothing is uploaded"))
    );
    assert_eq!(result["sha256"], sha(&bytes));
    assert_eq!(result["package"]["schema"], "asciiwall.pack-receipt/1");
    assert_eq!(result["package"]["validated"], true);
    assert_eq!(result["package"]["licenses"], json!(["CC0-1.0"]));
    let entries: Vec<&str> = result["package"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        entries,
        ["licenses/example.txt", "manifest.json", "scene.json"]
    );

    env.import(&archive);
    let exported = env.path("exported.asciiwall");
    let out = exported.to_str().unwrap();
    let (code, value) = env.run(&["package", "export", ID, "--output", out, "--confirm-review"]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["command"], "package.export");
    assert_eq!(value["result"]["receipt"]["target"], "package");
    assert_eq!(
        value["result"]["receipt"]["output_digest_sha256"],
        sha(&bytes),
        "re-exporting the installed tree reproduces the packed archive"
    );

    // An existing destination needs --overwrite and is left byte-for-byte unchanged without it.
    fs::write(&exported, b"existing bytes").unwrap();
    let (code, value) = env.run(&["package", "export", ID, "--output", out, "--confirm-review"]);
    assert_eq!(code, 2, "{value}");
    assert_eq!(fs::read(&exported).unwrap(), b"existing bytes");
    let (code, value) = env.run(&[
        "package",
        "export",
        ID,
        "--output",
        out,
        "--confirm-review",
        "--overwrite",
    ]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["receipt"]["replaced_existing"], true);
    assert_eq!(fs::read(&exported).unwrap(), bytes);

    let mut names: Vec<String> = fs::read_dir(env.dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["exported.asciiwall", "out.asciiwall", "root", "src"],
        "no staging file or verification root is left beside the outputs"
    );
}

#[test]
fn export_detects_a_tampered_installed_tree() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    let installed = env.import(&archive);
    fs::write(installed.join("licenses/example.txt"), "tampered").unwrap();
    let out = env.path("exported.asciiwall");
    let (code, value) = env.run(&[
        "package",
        "export",
        ID,
        "--output",
        out.to_str().unwrap(),
        "--confirm-review",
    ]);
    assert_eq!(code, 13, "{value}");
    assert!(!out.exists());
}

#[test]
fn remove_refuses_active_package_and_succeeds_after_it_is_released() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    let installed = env.import(&archive);
    assert!(installed.join("manifest.json").is_file());

    let active = env.root().join("data").join("active-wallpapers.json");
    fs::write(
        &active,
        serde_json::to_vec(&json!({ "active": [{ "id": ID, "version": "1.0.0" }] })).unwrap(),
    )
    .unwrap();
    let (code, value) = env.run(&["library", "remove", ID, "--version", "1.0.0"]);
    assert_eq!(code, 12, "{value}");
    assert_eq!(error_code(&value), "library.active-reference");
    assert!(
        installed.join("manifest.json").is_file(),
        "refusal leaves files intact"
    );
    let (_, listed) = env.run(&["library", "list"]);
    assert_eq!(listed["result"]["packages"][0]["active"], true);

    // Unreadable active state fails closed.
    fs::write(&active, b"{ not json").unwrap();
    let (code, value) = env.run(&["library", "remove", ID, "--version", "1.0.0"]);
    assert_eq!(code, 8, "{value}");
    assert!(installed.join("manifest.json").is_file());

    fs::remove_file(&active).unwrap();
    let (code, value) = env.run(&["library", "remove", ID, "--version", "1.0.0"]);
    assert_eq!(code, 0, "{value}");
    assert!(!installed.exists());
    let (_, listed) = env.run(&["library", "list"]);
    assert!(listed["result"]["packages"].as_array().unwrap().is_empty());
}

#[test]
fn offline_and_unopted_network_operations_make_no_request() {
    let env = Env::new();
    for args in [
        vec![
            "--offline",
            "library",
            "catalog",
            "refresh",
            "--allow-network",
            "--catalog-origin",
            ORIGIN,
        ],
        vec![
            "--offline",
            "library",
            "download",
            ID,
            "--version",
            "1.0.0",
            "--allow-network",
            "--catalog-origin",
            ORIGIN,
        ],
    ] {
        let (code, value) = env.run(&args);
        assert_eq!(code, 4, "{value}");
        assert_eq!(error_code(&value), "library.offline");
    }
    let (code, value) = env.run(&["library", "catalog", "refresh"]);
    assert_eq!(code, 5, "{value}");
    // Opted in, but this build carries no HTTPS transport: capability error, still no request.
    let (code, value) = env.run(&[
        "library",
        "catalog",
        "refresh",
        "--allow-network",
        "--catalog-origin",
        ORIGIN,
    ]);
    assert_eq!(code, 4, "{value}");
    assert_eq!(error_code(&value), "library.transport-unavailable");
    assert!(!env.root().join("catalog").join("index.json").exists());
}

/// Scripted transport that serves a catalog index and a package and counts requests.
#[derive(Clone)]
struct Mock {
    log: Rc<RefCell<Vec<String>>>,
    index: Vec<u8>,
    package: Vec<u8>,
}

impl CatalogTransport for Mock {
    fn certificate_validation(&self) -> CertificateValidation {
        CertificateValidation::PlatformRoots
    }

    fn send(
        &mut self,
        request: &TransportRequest,
        _cancel: &CancelFlag,
    ) -> Result<TransportResponse, TransportFailure> {
        let path = request.url.path().to_owned();
        self.log.borrow_mut().push(path.clone());
        let bytes = if path == "/v1/index.json" {
            self.index.clone()
        } else if path.starts_with("/v1/packages/") {
            self.package.clone()
        } else {
            return Err(TransportFailure::Connect);
        };
        Ok(TransportResponse::Body { status: 200, bytes })
    }
}

fn catalog_for(package: &[u8]) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "catalog_version": "1.0",
        "catalog_id": "test",
        "sequence": 1,
        "entries": [{
            "id": ID,
            "version": "1.0.0",
            "name": "Matrix Rain",
            "summary": "A procedural rain scene.",
            "source_kind": "scene",
            "license": "CC0-1.0",
            "authors": ["Fixture Author"],
            "tags": ["rain"],
            "engine_min_version": "0.1.0",
            "features_required": [],
            "capabilities_required": [],
            "capabilities_optional": [],
            "package": {
                "url": format!("{ORIGIN}/v1/packages/{ID}.asciiwall"),
                "sha256": sha(package),
                "size": package.len(),
            }
        }]
    }))
    .unwrap()
}

fn net(offline: bool) -> NetworkRequest {
    NetworkRequest {
        offline,
        allow_network: true,
        origin: Some(ORIGIN.to_owned()),
    }
}

#[test]
fn offline_refresh_with_a_transport_performs_no_request() {
    let env = Env::new();
    let roots = package::resolve_roots(Some(&env.root())).unwrap();
    let mock = Mock {
        log: Rc::default(),
        index: Vec::new(),
        package: Vec::new(),
    };
    let error = library::refresh(
        &roots,
        &net(true),
        Some(mock.clone()),
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert_eq!(error.code, "library.offline");
    assert!(mock.log.borrow().is_empty());
}

#[test]
fn verified_download_installs_without_applying() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    let package_bytes = fs::read(&archive).unwrap();
    let roots = package::resolve_roots(Some(&env.root())).unwrap();
    let token = CancellationToken::new();
    let mock = Mock {
        log: Rc::default(),
        index: catalog_for(&package_bytes),
        package: package_bytes.clone(),
    };

    let refreshed = library::refresh(&roots, &net(false), Some(mock.clone()), &token).unwrap();
    assert_eq!(refreshed.json["entries"], 1);
    assert_eq!(*mock.log.borrow(), ["/v1/index.json"]);

    // Search uses the cached catalog only and makes no request.
    let found = library::search(&roots, &["rain".to_owned()]).unwrap();
    assert_eq!(found.json["results"][0]["source"], "catalog");
    assert_eq!(found.json["network"], false);
    assert_eq!(mock.log.borrow().len(), 1);

    let downloaded =
        library::download(&roots, ID, "1.0.0", &net(false), Some(mock.clone()), &token).unwrap();
    assert_eq!(downloaded.json["installed"], true);
    assert_eq!(downloaded.json["applied"], false);
    assert_eq!(mock.log.borrow().len(), 2);
    assert!(
        !roots.data.join("active-wallpapers.json").exists(),
        "a downloaded package is never applied"
    );
    let listed = library::list(&roots).unwrap();
    assert_eq!(listed.json["packages"][0]["id"], ID);
    assert_eq!(listed.json["packages"][0]["active"], false);

    // A second download of an installed, cataloged version fetches nothing.
    let again =
        library::download(&roots, ID, "1.0.0", &net(false), Some(mock.clone()), &token).unwrap();
    assert_eq!(again.json["downloaded"], false);
    assert_eq!(mock.log.borrow().len(), 2);
}

#[test]
fn download_with_wrong_digest_installs_nothing() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    let package_bytes = fs::read(&archive).unwrap();
    let roots = package::resolve_roots(Some(&env.root())).unwrap();
    let token = CancellationToken::new();
    let mut tampered = package_bytes.clone();
    *tampered.last_mut().unwrap() ^= 0xff;
    let mock = Mock {
        log: Rc::default(),
        index: catalog_for(&package_bytes),
        package: tampered,
    };
    library::refresh(&roots, &net(false), Some(mock.clone()), &token).unwrap();
    let error =
        library::download(&roots, ID, "1.0.0", &net(false), Some(mock), &token).unwrap_err();
    assert_eq!(error.exit, 13);
    assert_eq!(error.code, "library.download-digest");
    let listed = library::list(&roots).unwrap();
    assert!(listed.json["packages"].as_array().unwrap().is_empty());
    assert!(!roots.library.join(ID).exists());
}

#[test]
fn refresh_rejects_catalog_entries_that_leave_the_approved_origin() {
    let env = Env::new();
    let roots = package::resolve_roots(Some(&env.root())).unwrap();
    let mut index: Value = serde_json::from_slice(&catalog_for(b"x")).unwrap();
    index["entries"][0]["package"]["url"] = json!("https://evil.example/p.asciiwall");
    let mock = Mock {
        log: Rc::default(),
        index: serde_json::to_vec(&index).unwrap(),
        package: Vec::new(),
    };
    let error =
        library::refresh(&roots, &net(false), Some(mock), &CancellationToken::new()).unwrap_err();
    assert_eq!(error.code, "library.catalog-invalid");
    assert!(!roots.catalog.join("index.json").exists());
}

#[test]
fn search_is_local_and_requires_terms() {
    let env = Env::new();
    let archive = env.pack(&env.source("src", "CC0 text\n"), "out.asciiwall");
    env.run(&["package", "import", archive.to_str().unwrap()]);
    let (code, value) = env.run(&["library", "search", "RAIN"]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["results"][0]["source"], "installed");
    assert_eq!(value["result"]["catalog_cached"], false);
    let (code, value) = env.run(&["library", "search", "nomatch"]);
    assert_eq!(code, 0);
    assert!(value["result"]["results"].as_array().unwrap().is_empty());
}
