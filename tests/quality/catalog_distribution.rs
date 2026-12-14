//! QA-120: scenario evidence for catalog and distribution edge cases EC-096 through EC-100.
//!
//! Every fixture is a source constant or is built in memory by the test; the only files written are
//! synthetic workflow files in an isolated temporary directory (EC-098). All keys are throwaway
//! Ed25519 test keys and no production secret, network access or third-party media is used. Each
//! scenario prints one `QA-120 receipt` line carrying the SHA-256 of the exact fixture bytes, the
//! observed outcome and `result=pass|fail`, so a run can be turned into an evidence record with
//! `scripts/evidence.py record`. The assertions cover only what the owning code does today; the
//! scenario notes in `docs/quality/edge-case-matrix.md` state what is not demonstrable (no HTTP
//! downloader, no curated-publication CI). Run:
//! `cargo test -p ascii-library --test catalog_distribution -- --nocapture`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use ascii_library::{
    CATALOG_DOMAIN_SEPARATOR, Envelope, ErrorCode, RemoteFile, TrustStore, verify_catalog,
};
use ascii_package::{
    Activation, BlockCode, Capability, CodecKind, DeviceBudgets, FormatSupport, HostProfile,
    Manifest, PackOptions, PackageFacts, PackageSource, Redistribution, SceneFeedState, SemVer,
    SourceFile, Trust, evaluate_compatibility, plan_export,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

const FIXTURE_MANIFEST: &[u8] =
    include_bytes!("../../crates/ascii-package/tests/fixtures/manifest.json");
const FIXTURE_SCENE: &[u8] = include_bytes!("../../crates/ascii-package/tests/fixtures/scene.json");
const KEY_ID: &str = "qa120-test-key";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
        out
    })
}

fn sha256(parts: &[&[u8]]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part);
    }
    hex(&digest.finalize())
}

fn receipt(ec: &str, fixture_hash: &str, outcome: &str) {
    println!("QA-120 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn repo_text(relative: &str) -> String {
    fs::read_to_string(repo_root().join(relative)).expect("read repository file")
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("qa120-workflows-{}-{sequence}", std::process::id()));
        fs::create_dir_all(&path).expect("create isolated test directory");
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// --- signed catalog helpers (throwaway key; the "network" is byte buffers) ---

fn signing_key() -> SigningKey {
    SigningKey::from_bytes(&[0x42; 32])
}

fn trust_store(key: &SigningKey) -> TrustStore {
    let mut trust = TrustStore::new();
    trust
        .add_key(KEY_ID, key.verifying_key().to_bytes())
        .expect("test key is acceptable");
    trust
}

fn sign(key: &SigningKey, bytes: &[u8]) -> Envelope {
    let mut message = CATALOG_DOMAIN_SEPARATOR.to_vec();
    message.extend_from_slice(bytes);
    Envelope {
        scheme: "ed25519".into(),
        key_id: KEY_ID.into(),
        signature: STANDARD.encode(key.sign(&message).to_bytes()),
    }
}

fn package_hash() -> String {
    hex(&Sha256::digest(FIXTURE_MANIFEST))
}

/// One catalog entry for the fixture package. `features` and `engine_min` are the catalog's
/// (possibly false) claims; the real package is `FIXTURE_MANIFEST`.
fn entry_json(features: &[&str], engine_min: &str, license: &str) -> String {
    let features = features
        .iter()
        .map(|feature| format!("\"{feature}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"id":"org.asciiwall.examples.matrix-rain","version":"1.0.0","name":"Matrix Rain - Documentation Fixture","summary":"A proposed built-in rain scene with optional passive click ripples; not a published wallpaper.","source_kind":"scene","license":"{license}","authors":["AsciiWall documentation example"],"tags":["procedural","rain","monochrome"],"engine_min_version":"{engine_min}","features_required":[{features}],"capabilities_required":[],"capabilities_optional":["pointer-buttons","pointer-position"],"package":{{"url":"https://downloads.asciiwall.test/matrix-rain.asciiwall","sha256":"{}","size":{}}}}}"#,
        package_hash(),
        FIXTURE_MANIFEST.len()
    )
}

fn catalog_json(entry: &str) -> String {
    format!(
        r#"{{"catalog_version":"1.0","catalog_id":"org.asciiwall.test","sequence":1,"published_at":"2026-11-11T00:00:00Z","expires_at":"2026-12-11T00:00:00Z","entries":[{entry}]}}"#
    )
}

fn real_manifest() -> Manifest {
    serde_json::from_slice(FIXTURE_MANIFEST).expect("fixture manifest parses")
}

fn host() -> HostProfile {
    let support = vec![FormatSupport {
        major: 1,
        max_minor: 0,
    }];
    HostProfile {
        app_version: SemVer::parse("1.4.0").expect("semver"),
        package_formats: support.clone(),
        scene_versions: support.clone(),
        clip_binary_versions: support,
        catalog_schema_version: 1,
        config_version: 1,
        ipc_version: 1,
        features: ["scene-v1", "image-v1"]
            .into_iter()
            .map(String::from)
            .collect(),
        codecs: BTreeSet::from([CodecKind::ImageDecode]),
        builtin_fonts: BTreeSet::from(["system-mono".to_owned()]),
        package_font_supported: true,
        budgets: DeviceBudgets {
            max_total_asset_bytes: 1 << 20,
            max_grid_columns: 400,
        },
        capabilities: BTreeMap::from([(Capability::PointerButtons, SceneFeedState::Supported)]),
        preview_only_on_missing_interaction: false,
    }
}

fn decide(manifest: &Manifest) -> (Activation, Vec<&'static str>) {
    let scene: ascii_package::Scene =
        serde_json::from_slice(FIXTURE_SCENE).expect("fixture scene parses");
    let facts = PackageFacts::from_manifest(manifest, Some(&scene), &package_hash());
    let report = evaluate_compatibility(&facts, &host(), Trust::Verified);
    (report.activation, report.reason_codes())
}

// --- EC-096 ---

#[test]
fn ec_096_resume_with_changed_bytes_is_rejected_by_the_whole_file_hash() {
    // The signed catalog pins the whole package; the first half arrives, the transfer is
    // interrupted, and the "resumed" tail comes from a different (changed) object.
    let original: Vec<u8> = (0..4096u32).map(|n| (n % 251) as u8).collect();
    let pinned = RemoteFile {
        url: "https://downloads.asciiwall.test/partial.asciiwall".into(),
        sha256: hex(&Sha256::digest(&original)),
        size: original.len() as u64,
    };
    pinned
        .verify_bytes(&original)
        .expect("unchanged bytes verify");

    let split = 2048;
    let mut same_length_changed = original[..split].to_vec();
    let mut tail = original[split..].to_vec();
    tail[100] ^= 0x01;
    same_length_changed.extend_from_slice(&tail);
    assert_eq!(
        pinned.verify_bytes(&same_length_changed).unwrap_err().code,
        ErrorCode::HashMismatch,
        "one flipped byte after the resume point must fail the whole-file hash"
    );

    let mut shorter = original[..split].to_vec();
    shorter.extend_from_slice(&original[split..original.len() - 7]);
    assert_eq!(
        pinned.verify_bytes(&shorter).unwrap_err().code,
        ErrorCode::SizeMismatch
    );
    let mut longer = original.clone();
    longer.extend_from_slice(b"appended");
    assert_eq!(
        pinned.verify_bytes(&longer).unwrap_err().code,
        ErrorCode::SizeMismatch
    );
    // The partial prefix alone is never an acceptable package.
    assert_eq!(
        pinned.verify_bytes(&original[..split]).unwrap_err().code,
        ErrorCode::SizeMismatch
    );
    // Restarting from byte zero with the original object verifies again.
    pinned
        .verify_bytes(&original.clone())
        .expect("restart succeeds");

    let hash = sha256(&[&original, &same_length_changed, &shorter]);
    receipt(
        "EC-096",
        &hash,
        "changed-resume-tail-hash-mismatch-length-change-size-mismatch-prefix-rejected-restart-verifies-no-http-resume-downloader-exists",
    );
}

// --- EC-097 ---

#[test]
fn ec_097_catalog_feature_claims_never_decide_activation() {
    let key = signing_key();
    let manifest = real_manifest();
    let baseline = decide(&manifest);
    assert_eq!(baseline.0, Activation::Live, "{:?}", baseline.1);

    // (a) The signed catalog claims a feature set the host lacks; the real package is fine.
    let claims_incompatible =
        catalog_json(&entry_json(&["scene-v1", "hdr-v9"], "0.1.0", "CC0-1.0"));
    let trusted_a = verify_catalog(
        claims_incompatible.as_bytes(),
        &sign(&key, claims_incompatible.as_bytes()),
        &trust_store(&key),
    )
    .expect("a well-formed signed catalog verifies; the claim is only metadata");
    let entry_a = &trusted_a.catalog().entries[0];
    assert!(entry_a.features_required.iter().any(|f| f == "hdr-v9"));
    assert_eq!(
        entry_a
            .check_manifest_agreement(&manifest)
            .unwrap_err()
            .code,
        ErrorCode::ManifestMismatch,
        "disagreement with the real manifest blocks remote installation"
    );
    // Activation is computed from the real package facts and the host only.
    assert_eq!(decide(&manifest), baseline);

    // (b) The catalog claims a compatible set; the real package needs an unknown feature.
    let claims_compatible = catalog_json(&entry_json(&["scene-v1"], "0.1.0", "CC0-1.0"));
    let trusted_b = verify_catalog(
        claims_compatible.as_bytes(),
        &sign(&key, claims_compatible.as_bytes()),
        &trust_store(&key),
    )
    .expect("signed catalog verifies");
    let entry_b = &trusted_b.catalog().entries[0];
    let mut hostile = real_manifest();
    hostile.engine.features_required.push("hdr-v9".into());
    assert_eq!(
        entry_b.check_manifest_agreement(&hostile).unwrap_err().code,
        ErrorCode::ManifestMismatch
    );
    let (activation, reasons) = decide(&hostile);
    assert_eq!(activation, Activation::Blocked);
    assert_eq!(reasons, vec!["feature-unknown"]);

    // (c) A false engine-minimum claim is also caught and does not move activation.
    let claims_old_engine = catalog_json(&entry_json(&["scene-v1"], "0.0.1", "CC0-1.0"));
    let trusted_c = verify_catalog(
        claims_old_engine.as_bytes(),
        &sign(&key, claims_old_engine.as_bytes()),
        &trust_store(&key),
    )
    .expect("signed catalog verifies");
    let mut needs_newer_engine = real_manifest();
    needs_newer_engine.engine.min_version = "9.0.0".into();
    assert_eq!(
        trusted_c.catalog().entries[0]
            .check_manifest_agreement(&needs_newer_engine)
            .unwrap_err()
            .code,
        ErrorCode::ManifestMismatch
    );
    let (activation, reasons) = decide(&needs_newer_engine);
    assert_eq!(activation, Activation::Blocked);
    assert_eq!(reasons, vec!["engine-too-old"]);

    let hash = sha256(&[
        claims_incompatible.as_bytes(),
        claims_compatible.as_bytes(),
        claims_old_engine.as_bytes(),
        FIXTURE_MANIFEST,
    ]);
    receipt(
        "EC-097",
        &hash,
        "false-feature-and-engine-claims-blocked-by-manifest-agreement-activation-computed-from-real-package-facts-install-wiring-awaits-downloader",
    );
}

// --- EC-098 ---

const SAFE_WORKFLOW: &str = "name: Safe\non:\n  pull_request:\npermissions:\n  contents: read\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n        with:\n          persist-credentials: false\n      - run: cargo test\n";
const HOSTILE_TARGET: &str = "name: Hostile target\non:\n  pull_request_target:\npermissions:\n  contents: read\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n        with:\n          persist-credentials: false\n      - run: ./build.sh\n";
const HOSTILE_SECRET: &str = "name: Hostile secret\non:\n  pull_request:\npermissions:\n  contents: write\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n        with:\n          persist-credentials: false\n      - run: ./publish.sh\n        env:\n          KEY: ${{ secrets.RELEASE_SIGNING_KEY }}\n";
const HOSTILE_PRIVILEGED: &str = "name: Release\non:\n  pull_request:\npermissions:\n  contents: read\njobs:\n  release:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n        with:\n          persist-credentials: false\n";
const HOSTILE_UNPINNED: &str = "name: Unpinned\non:\n  pull_request:\npermissions:\n  contents: read\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          persist-credentials: false\n";

/// Runs the repository's own workflow trust lint (`scripts/check-workflows.py`) on one file.
fn lint(path: &Path) -> Vec<String> {
    let script = repo_root().join("scripts/check-workflows.py");
    let code = "import importlib.util, pathlib, sys\n\
                spec = importlib.util.spec_from_file_location('check_workflows', sys.argv[1])\n\
                module = importlib.util.module_from_spec(spec)\n\
                spec.loader.exec_module(module)\n\
                for error in module.check(pathlib.Path(sys.argv[2])):\n\
                \x20   print(error)\n";
    let output = ["python", "python3"]
        .iter()
        .find_map(|python| {
            Command::new(python)
                .args(["-I", "-c", code])
                .arg(&script)
                .arg(path)
                .output()
                .ok()
                .filter(|output| output.status.success())
        })
        .expect("python must be available to run the repository workflow lint");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn ec_098_untrusted_pr_workflow_changes_cannot_gain_secrets_or_release_privileges() {
    let directory = TestDirectory::new();
    let write = |name: &str, text: &str| {
        let path = directory.0.join(name);
        fs::write(&path, text).expect("write synthetic workflow");
        path
    };

    assert_eq!(
        lint(&write("safe.yml", SAFE_WORKFLOW)),
        Vec::<String>::new()
    );

    let target = lint(&write("hostile-target.yml", HOSTILE_TARGET));
    assert!(
        target
            .iter()
            .any(|e| e.contains("pull_request_target is forbidden")),
        "{target:?}"
    );
    let secret = lint(&write("hostile-secret.yml", HOSTILE_SECRET));
    assert!(
        secret.iter().any(|e| e.contains("write permission")),
        "{secret:?}"
    );
    assert!(
        secret.iter().any(|e| e.contains("non-default secret")),
        "{secret:?}"
    );
    let privileged = lint(&write("release-sign-publish.yml", HOSTILE_PRIVILEGED));
    assert!(
        privileged
            .iter()
            .any(|e| e.contains("privileged workflow must not run on pull_request")),
        "{privileged:?}"
    );
    assert!(
        privileged
            .iter()
            .any(|e| e.contains("protected environment")),
        "{privileged:?}"
    );
    let unpinned = lint(&write("unpinned.yml", HOSTILE_UNPINNED));
    assert!(
        unpinned
            .iter()
            .any(|e| e.contains("not pinned to a full commit SHA")),
        "{unpinned:?}"
    );

    // Every real workflow in this repository passes the same lint, so a PR that only edits
    // workflow files cannot introduce a secret, a write permission or a privileged trigger
    // without the lint rejecting it.
    let workflows = repo_root().join(".github/workflows");
    let mut names = Vec::new();
    for item in fs::read_dir(&workflows).expect("read workflows") {
        let path = item.expect("workflow entry").path();
        if path.extension().is_some_and(|ext| ext == "yml") {
            let errors = lint(&path);
            assert!(errors.is_empty(), "{}: {errors:?}", path.display());
            names.push(
                path.file_name()
                    .expect("name")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    assert!(names.iter().any(|name| name == "release-sign-publish.yml"));
    let release =
        fs::read_to_string(workflows.join("release-sign-publish.yml")).expect("release workflow");
    assert!(
        !release.contains("pull_request"),
        "release workflow must not be PR-triggered"
    );
    assert!(
        release.contains("environment:"),
        "release workflow must use a protected environment"
    );

    let hash = sha256(&[
        SAFE_WORKFLOW.as_bytes(),
        HOSTILE_TARGET.as_bytes(),
        HOSTILE_SECRET.as_bytes(),
        HOSTILE_PRIVILEGED.as_bytes(),
        HOSTILE_UNPINNED.as_bytes(),
    ]);
    receipt(
        "EC-098",
        &hash,
        "workflow-trust-lint-rejects-pull-request-target-secrets-write-permissions-privileged-pr-triggers-and-unpinned-actions-all-real-workflows-pass-no-hosted-fork-pr-run-performed",
    );
}

// --- EC-099 ---

#[test]
fn ec_099_large_assets_are_redirected_to_pinned_artifact_storage() {
    let structure = repo_text("docs/library/repository-structure.md");
    let pipeline = repo_text("docs/library/release-pipeline-and-distribution.md");
    let contributing = repo_text("CONTRIBUTING.md");
    assert!(
        structure.contains("Keep large media and built packages in versioned release artifacts")
    );
    assert!(structure.contains("Ordinary Git history is a poor distribution path"));
    assert!(structure.contains("pinned digest, exact origin, license proof, and size limit"));
    assert!(structure.contains("No mutable 'latest video' URLs"));
    assert!(pipeline.contains("Large artifacts live outside ordinary Git history"));
    assert!(contributing.contains("must not accumulate a large media collection"));

    // The storage the policy redirects to is pinned: a catalog entry without a lowercase 64-hex
    // digest, with a zero or over-limit size, or on a non-HTTPS origin is rejected.
    let key = signing_key();
    let verify = |entry: String| {
        let catalog = catalog_json(&entry);
        verify_catalog(
            catalog.as_bytes(),
            &sign(&key, catalog.as_bytes()),
            &trust_store(&key),
        )
        .map(|_| ())
    };
    let good = entry_json(&["scene-v1"], "0.1.0", "CC0-1.0");
    verify(good.clone()).expect("pinned entry verifies");
    let digest = package_hash();
    let size = FIXTURE_MANIFEST.len().to_string();
    let mutations = [
        (
            good.replace(&digest, &"0".repeat(63)),
            ErrorCode::SchemaViolation,
        ),
        (
            good.replace(&digest, &digest.to_uppercase()),
            ErrorCode::SchemaViolation,
        ),
        (
            good.replace(&format!("\"size\":{size}"), "\"size\":0"),
            ErrorCode::SchemaViolation,
        ),
        (
            good.replace(&format!("\"size\":{size}"), "\"size\":1073741825"),
            ErrorCode::SchemaViolation,
        ),
        (
            good.replace("https://downloads", "http://downloads"),
            ErrorCode::InvalidUrl,
        ),
        (
            good.replace("https://downloads", "https://user:pw@downloads"),
            ErrorCode::InvalidUrl,
        ),
    ];
    for (entry, expected) in mutations {
        assert_eq!(verify(entry).unwrap_err().code, expected);
    }

    let hash = sha256(&[
        structure.as_bytes(),
        pipeline.as_bytes(),
        contributing.as_bytes(),
        good.as_bytes(),
    ]);
    receipt(
        "EC-099",
        &hash,
        "policy-text-redirects-large-media-to-digest-pinned-release-artifacts-catalog-rejects-unpinned-or-non-https-artifacts-no-automated-pr-size-gate-exists",
    );
}

// --- EC-100 ---

fn source_file(path: &str, license: &str) -> SourceFile {
    SourceFile {
        path: path.into(),
        media_type: "application/octet-stream".into(),
        size: 100,
        sha256: "0".repeat(64),
        license: license.into(),
        attribution: None,
        redistribution: Redistribution::Approved,
        available: true,
    }
}

fn package_source() -> PackageSource {
    PackageSource {
        manifest: real_manifest(),
        files: vec![
            source_file("scene.json", "CC0-1.0"),
            source_file("licenses/example.txt", "CC0-1.0"),
        ],
        scene_refs: vec![],
        baked: None,
        license_texts: BTreeMap::new(),
    }
}

#[test]
fn ec_100_unclear_or_missing_license_blocks_publication() {
    plan_export(&package_source(), &PackOptions::default())
        .expect("a fully licensed synthetic package plans cleanly");

    // Rights status unknown for the source asset: blocked.
    let mut unknown = package_source();
    unknown.files[0].redistribution = Redistribution::Unknown;
    let blocks = plan_export(&unknown, &PackOptions::default()).unwrap_err();
    assert!(
        blocks
            .iter()
            .any(|b| b.code == BlockCode::SourceRedistributionNotApproved)
    );

    // Declared license text missing from the package: blocked.
    let mut missing_text = package_source();
    missing_text
        .files
        .retain(|f| f.path != "licenses/example.txt");
    let blocks = plan_export(&missing_text, &PackOptions::default()).unwrap_err();
    assert!(blocks.iter().any(|b| b.code == BlockCode::MissingFile));

    // A custom LicenseRef with no text is unclear attribution: blocked.
    let mut licenseref = package_source();
    licenseref.files[0].license = "LicenseRef-unreviewed".into();
    let blocks = plan_export(&licenseref, &PackOptions::default()).unwrap_err();
    assert!(
        blocks
            .iter()
            .any(|b| b.code == BlockCode::LicenseTextMissing)
    );

    // A catalog entry whose license is empty never verifies.
    let key = signing_key();
    let catalog = catalog_json(&entry_json(&["scene-v1"], "0.1.0", ""));
    let error = verify_catalog(
        catalog.as_bytes(),
        &sign(&key, catalog.as_bytes()),
        &trust_store(&key),
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::SchemaViolation);
    assert_eq!(error.location, "$.entries[0].license");

    let hash = sha256(&[FIXTURE_MANIFEST, catalog.as_bytes()]);
    receipt(
        "EC-100",
        &hash,
        "unknown-rights-missing-license-text-and-unreviewed-licenseref-block-export-planning-empty-catalog-license-rejected-no-curated-publication-ci-or-human-review-queue-exists",
    );
}
