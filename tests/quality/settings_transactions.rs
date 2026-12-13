//! QA-117: scenario evidence for settings and transaction edge cases EC-081 through EC-085.
//!
//! Every fixture is a source constant or is written to a unique temporary directory by the test.
//! Each scenario prints one `QA-117 receipt` line carrying the SHA-256 of the exact fixture bytes
//! and the observed outcome, so a run can be turned into an evidence record with
//! `scripts/evidence.py record`. Run:
//! `cargo test -p ascii-package --test settings_transactions -- --nocapture`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use ascii_config::{
    ConfigError, ControllerStatus, Registry, ResolveError, SettingChange, SettingKey, SettingValue,
    SettingsController, policy_descriptors,
};
use ascii_core::{AssignmentId, CancellationToken};
use ascii_package::{AssetInventory, ErrorKind, InventoryEntry, validate_manifest};
use ascii_runtime::{
    ApplyInput, AssignmentController, AssignmentHost, CompletionOutcome, PreparationDispatchError,
    ReasonCode, SwitchFailure, SwitchResolution, SwitchTransition,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("qa117-settings-{}-{sequence}", std::process::id()));
        fs::create_dir_all(&path).expect("create isolated test directory");
        Self(path)
    }

    fn config(&self) -> PathBuf {
        self.0.join("settings.toml")
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256(parts: &[&[u8]]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part);
    }
    digest
        .finalize()
        .iter()
        .fold(String::new(), |mut out, byte| {
            write!(out, "{byte:02x}").expect("writing to a String cannot fail");
            out
        })
}

fn receipt(ec: &str, fixture_hash: &str, outcome: &str) {
    println!("QA-117 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

fn key(value: &str) -> SettingKey {
    SettingKey::new(value).expect("valid fixture key")
}

fn policy_controller(directory: &TestDirectory) -> SettingsController {
    let registry = Arc::new(Registry::new(policy_descriptors().expect("descriptors")).unwrap());
    SettingsController::open(directory.config(), registry).expect("open controller")
}

const RESUME: &str = "visibility.resume-threshold";
const COVERED: &str = "visibility.covered-threshold";

/// EC-081 (P0): non-finite numbers and inverted cross-field thresholds are rejected before any
/// durable write or snapshot publication.
#[test]
fn ec_081_non_finite_and_inverted_thresholds_are_rejected() {
    // Constructor and document layers refuse non-finite numbers.
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(SettingValue::number(value).is_err(), "accepted {value}");
    }

    let directory = TestDirectory::new();
    let controller = policy_controller(&directory);
    let before = controller.snapshot().unwrap();
    assert_eq!(before.revision(), 0);

    // A directly constructed non-finite value cannot be persisted.
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let result = controller.apply_batch(
            0,
            &[(key(RESUME), SettingChange::Set(SettingValue::Number(value)))],
        );
        assert!(
            matches!(result, Err(ConfigError::InvalidPersistentValue { .. })),
            "non-finite {value} was not rejected: {result:?}"
        );
    }

    // Inverted pair: resume threshold must stay below the covered threshold.
    let inverted = [
        (key(RESUME), SettingChange::Set(SettingValue::Number(0.9))),
        (key(COVERED), SettingChange::Set(SettingValue::Number(0.6))),
    ];
    let result = controller.apply_batch(0, &inverted);
    assert!(
        matches!(
            result,
            Err(ConfigError::Resolution(
                ResolveError::SemanticViolation { .. }
            ))
        ),
        "inverted thresholds were accepted: {result:?}"
    );
    // Equal values are also an inverted/degenerate range.
    let equal = [
        (key(RESUME), SettingChange::Set(SettingValue::Number(0.7))),
        (key(COVERED), SettingChange::Set(SettingValue::Number(0.7))),
    ];
    assert!(controller.apply_batch(0, &equal).is_err());

    // Nothing was written or published.
    assert!(!directory.config().exists());
    let after = controller.snapshot().unwrap();
    assert_eq!(after.revision(), 0);
    assert!(after.overrides().is_empty());

    // A persisted document carrying a non-finite value is not accepted as writable state.
    let nan_doc = format!(
        "schema_version = 1\nrevision = 3\n[settings]\n\"{RESUME}\" = nan\n\"{COVERED}\" = inf\n"
    );
    let document_directory = TestDirectory::new();
    fs::write(document_directory.config(), &nan_doc).unwrap();
    let reopened = policy_controller(&document_directory);
    assert_ne!(reopened.status().unwrap(), ControllerStatus::Ready);
    assert!(reopened.snapshot().unwrap().overrides().is_empty());
    assert_eq!(
        fs::read_to_string(document_directory.config()).unwrap(),
        nan_doc,
        "invalid document must not be rewritten"
    );

    // A valid ordered pair still commits, proving the rejection was specific.
    let valid = [
        (key(RESUME), SettingChange::Set(SettingValue::Number(0.5))),
        (key(COVERED), SettingChange::Set(SettingValue::Number(0.8))),
    ];
    let snapshot = controller.apply_batch(0, &valid).expect("ordered pair");
    assert_eq!(snapshot.revision(), 1);

    let hash = sha256(&[
        b"NaN,Infinity,-Infinity",
        nan_doc.as_bytes(),
        b"resume=0.9,covered=0.6",
    ]);
    receipt(
        "EC-081",
        &hash,
        "non-finite-and-inverted-rejected-no-write-valid-pair-commits",
    );
}

/// EC-082 (P1): an unknown (typo) setting key is rejected and never reinterpreted as the
/// intended key.
#[test]
fn ec_082_unknown_setting_typo_is_rejected_without_reinterpretation() {
    let typo = "visibility.resume-treshold";
    assert!(SettingKey::new(typo).is_ok(), "typo is a well-formed key");

    let registry = Registry::new(policy_descriptors().expect("descriptors")).unwrap();
    assert!(registry.get_str(typo).is_none());
    assert!(registry.get_str(RESUME).is_some());

    let directory = TestDirectory::new();
    let controller = policy_controller(&directory);
    let default_resume = controller
        .snapshot()
        .unwrap()
        .effective()
        .get(&key(RESUME))
        .unwrap()
        .requested()
        .clone();
    let result = controller.apply_batch(
        0,
        &[(key(typo), SettingChange::Set(SettingValue::Number(0.4)))],
    );
    assert_eq!(result, Err(ConfigError::UnknownSetting(key(typo))));
    assert!(!directory.config().exists());
    let snapshot = controller.snapshot().unwrap();
    assert_eq!(snapshot.revision(), 0);
    assert_eq!(
        snapshot.effective().get(&key(RESUME)).unwrap().requested(),
        &default_resume,
        "the intended key must keep its default"
    );

    // A persisted document with the typo is not silently accepted or rewritten.
    let doc = format!("schema_version = 1\nrevision = 2\n[settings]\n\"{typo}\" = 0.4\n");
    let document_directory = TestDirectory::new();
    fs::write(document_directory.config(), &doc).unwrap();
    let reopened = policy_controller(&document_directory);
    assert_eq!(
        reopened.status().unwrap(),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::UnknownSetting(key(typo)))
    );
    assert_eq!(
        reopened
            .snapshot()
            .unwrap()
            .effective()
            .get(&key(RESUME))
            .unwrap()
            .requested(),
        &default_resume
    );
    assert!(
        reopened
            .apply_batch(
                2,
                &[(key(RESUME), SettingChange::Set(SettingValue::Number(0.4)))]
            )
            .is_err(),
        "read-only document must refuse writes"
    );
    assert_eq!(
        fs::read_to_string(document_directory.config()).unwrap(),
        doc
    );

    let hash = sha256(&[typo.as_bytes(), doc.as_bytes()]);
    receipt(
        "EC-082",
        &hash,
        "UnknownSetting-no-write-document-read-only-no-reinterpretation",
    );
}

const ASSET_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn manifest(mutate: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut manifest = json!({
        "format": "asciiwall",
        "format_version": "1.0",
        "id": "example.package",
        "version": "1.2.3",
        "name": "Example",
        "summary": "Synthetic QA-117 package",
        "authors": [{ "name": "Fixture Author" }],
        "license": "CC0-1.0",
        "license_files": ["licenses/package.txt"],
        "engine": { "min_version": "1.0.0", "features_required": [] },
        "source": { "kind": "image", "path": "assets/source.png" },
        "capabilities": { "required": [], "optional": [] },
        "settings": {},
        "tags": [],
        "assets": [
            {
                "path": "assets/source.png",
                "media_type": "image/png",
                "sha256": ASSET_HASH,
                "size": 0,
                "license": "CC0-1.0"
            },
            {
                "path": "licenses/package.txt",
                "media_type": "text/plain",
                "sha256": ASSET_HASH,
                "size": 0,
                "license": "CC0-1.0"
            }
        ]
    });
    mutate(&mut manifest);
    serde_json::to_vec(&manifest).unwrap()
}

fn inventory() -> AssetInventory {
    let entry = || InventoryEntry {
        size: 0,
        sha256: ASSET_HASH.to_owned(),
    };
    AssetInventory {
        assets: BTreeMap::from([
            ("assets/source.png".to_owned(), entry()),
            ("licenses/package.txt".to_owned(), entry()),
        ]),
        directories: Default::default(),
        duplicate_paths: Vec::new(),
        license_texts: Default::default(),
    }
}

/// EC-083 (P0): a package that tries to grant itself permissions, network access or developer
/// mode through nonportable keys is rejected.
#[test]
fn ec_083_package_cannot_grant_permission_or_network() {
    let baseline = manifest(|_| {});
    validate_manifest(&baseline, &inventory()).expect("baseline synthetic package is valid");

    let attempts: Vec<(&str, Vec<u8>)> = vec![
        (
            "settings.network",
            manifest(|m| m["settings"] = json!({ "network": true })),
        ),
        (
            "settings.network.enabled",
            manifest(|m| m["settings"] = json!({ "network.enabled": true })),
        ),
        (
            "settings.permissions",
            manifest(|m| m["settings"] = json!({ "permissions": ["network", "filesystem"] })),
        ),
        (
            "settings.developer-mode",
            manifest(|m| m["settings"] = json!({ "developer-mode": true })),
        ),
        (
            "top-level permissions",
            manifest(|m| m["permissions"] = json!({ "network": true })),
        ),
        (
            "top-level network",
            manifest(|m| m["network"] = json!({ "allow": ["https://example.invalid"] })),
        ),
        (
            "capabilities.grant",
            manifest(|m| m["capabilities"]["grant"] = json!(["network"])),
        ),
    ];
    let mut digest_input: Vec<&[u8]> = vec![&baseline];
    for (name, bytes) in &attempts {
        let error = validate_manifest(bytes, &inventory())
            .expect_err(&format!("package attempt {name} was accepted"));
        assert_eq!(error.kind, ErrorKind::Structural, "attempt {name}");
        digest_input.push(bytes);
    }
    let hash = sha256(&digest_input);
    receipt(
        "EC-083",
        &hash,
        "seven-grant-attempts-rejected-Structural-baseline-accepted",
    );
}

#[derive(Clone, Copy)]
struct Input {
    id: u8,
    corrupt: bool,
}

struct Resource {
    id: u8,
    drops: Arc<AtomicUsize>,
}

impl Drop for Resource {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

struct Host {
    drops: Arc<AtomicUsize>,
}

impl AssignmentHost for Host {
    type Input = Input;
    type Prepared = Resource;
    type Attached = Resource;
    type Active = Resource;

    fn validate(&mut self, _: &Input) -> Result<(), ReasonCode> {
        Ok(())
    }

    fn prepare(&mut self, input: Input, _: &CancellationToken) -> Result<Resource, ReasonCode> {
        if input.corrupt {
            Err(ReasonCode::PreparationFailed)
        } else {
            Ok(Resource {
                id: input.id,
                drops: Arc::clone(&self.drops),
            })
        }
    }

    fn attach_hidden(&mut self, prepared: Resource) -> Result<Resource, SwitchFailure> {
        Ok(prepared)
    }

    fn switch(
        &mut self,
        _: Option<&Resource>,
        attached: Resource,
        _: SwitchTransition,
    ) -> Result<Resource, SwitchFailure> {
        Ok(attached)
    }

    fn reconcile_switch(&mut self, _: Option<&Resource>) -> SwitchResolution<Resource> {
        SwitchResolution::Indeterminate
    }
}

fn assignment(value: u8) -> AssignmentId {
    AssignmentId::new([value; 16]).expect("nonzero assignment id")
}

fn apply(id: u8, corrupt: bool) -> ApplyInput<Input> {
    ApplyInput {
        assignment: assignment(id),
        transition: SwitchTransition::Immediate,
        payload: Input { id, corrupt },
    }
}

/// EC-084 (P1): rapid changes and delayed jobs resolve so only the newest generation wins.
#[test]
fn ec_084_rapid_changes_and_delayed_jobs_newest_generation_wins() {
    // Rapid settings edits: a writer holding a stale revision cannot overwrite the newest one.
    let directory = TestDirectory::new();
    let controller = policy_controller(&directory);
    let mut applied = 0;
    for step in 0..5_u8 {
        let value = 0.1 + f64::from(step) * 0.1;
        let snapshot = controller
            .apply_batch(
                u64::from(step),
                &[(key(RESUME), SettingChange::Set(SettingValue::Number(value)))],
            )
            .expect("sequential slider edit");
        applied = snapshot.revision();
    }
    assert_eq!(applied, 5);
    let stale = controller.apply_batch(
        2,
        &[(key(RESUME), SettingChange::Set(SettingValue::Number(0.01)))],
    );
    assert!(matches!(
        stale,
        Err(ConfigError::Conflict {
            expected: 2,
            current: 5
        })
    ));
    let newest = controller.snapshot().unwrap();
    assert_eq!(newest.revision(), 5);
    assert_eq!(
        newest.overrides().get(&key(RESUME)),
        Some(&SettingValue::Number(0.1 + 4.0 * 0.1))
    );

    // Rapid delayed jobs: five requests issued before any job runs. Only the newest executes.
    let drops = Arc::new(AtomicUsize::new(0));
    let mut host = Host {
        drops: Arc::clone(&drops),
    };
    let mut controller = AssignmentController::<Resource>::new();
    let mut jobs = Vec::new();
    for id in 1..=5_u8 {
        jobs.push(
            controller
                .request(apply(id, false), &mut host)
                .expect("request"),
        );
    }
    let newest_job = jobs.pop().unwrap();
    let newest_generation = newest_job.generation();
    for job in jobs {
        assert!(
            matches!(
                job.try_execute(&mut host),
                Err(PreparationDispatchError::Cancelled)
            ),
            "superseded job must not start"
        );
    }
    // A job already finished when a newer request arrives is discarded as stale.
    let completion = newest_job.try_execute(&mut host).expect("newest runs");
    let newer = controller
        .request(apply(6, false), &mut host)
        .expect("request");
    assert_eq!(
        controller.complete_preparation(completion, &mut host),
        CompletionOutcome::Stale
    );
    assert_eq!(drops.load(Ordering::SeqCst), 1, "stale resource released");
    assert!(controller.active_resource().is_none());
    let completion = newer.try_execute(&mut host).expect("newer runs");
    assert!(completion.generation() > newest_generation);
    assert_eq!(
        controller.complete_preparation(completion, &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(controller.active_resource().map(|r| r.id), Some(6));
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(6)));

    let hash = sha256(&[b"five-edits-stale-rev-2", b"five-requests-then-sixth"]);
    receipt(
        "EC-084",
        &hash,
        "stale-revision-Conflict-superseded-jobs-Cancelled-stale-completion-discarded-newest-active",
    );
}

/// EC-085 (P0): when the new source fails to decode, the previous wallpaper stays valid.
#[test]
fn ec_085_failed_source_decode_keeps_previous_wallpaper_valid() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut host = Host {
        drops: Arc::clone(&drops),
    };
    let mut controller = AssignmentController::<Resource>::new();

    let job = controller.request(apply(1, false), &mut host).unwrap();
    let generation = job.generation();
    let completion = job.try_execute(&mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(completion, &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(controller.active_resource().map(|r| r.id), Some(1));

    // The replacement source (synthetic corrupt bytes) fails to decode during preparation.
    let job = controller.request(apply(2, true), &mut host).unwrap();
    let completion = job.try_execute(&mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(completion, &mut host),
        CompletionOutcome::Failed(ReasonCode::PreparationFailed)
    );
    let snapshot = controller.snapshot();
    assert_eq!(snapshot.reason, Some(ReasonCode::PreparationFailed));
    assert_eq!(snapshot.active_assignment, Some(assignment(1)));
    assert_eq!(snapshot.active_generation, Some(generation));
    assert_eq!(snapshot.pending_assignment, None);
    assert_eq!(controller.active_resource().map(|r| r.id), Some(1));
    assert_eq!(drops.load(Ordering::SeqCst), 0, "previous was not released");

    // A later valid source still applies and releases the previous resource.
    let job = controller.request(apply(3, false), &mut host).unwrap();
    let completion = job.try_execute(&mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(completion, &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(controller.active_resource().map(|r| r.id), Some(3));

    let hash = sha256(&[b"valid-source-1", b"corrupt-source-2", b"valid-source-3"]);
    receipt(
        "EC-085",
        &hash,
        "PreparationFailed-previous-active-unchanged-not-released-recovery-commits",
    );
}
