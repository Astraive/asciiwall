//! QA-002 (H07): permanent rejection corpus for the untrusted-input parsers.
//!
//! The corpus under `tests/fixtures/ascii-package/regression/` holds minimized, synthetic,
//! CC0 samples for archive headers and paths, manifest duplicate keys, scene graphs, clip binary
//! arithmetic and IPC envelopes. `validate_regression_corpus` replays every sample against the
//! owning parser and reports samples that are accepted, tampered with or missing metadata.
//! It also checks that the 120 edge-case IDs each map to exactly one scenario evidence issue and
//! to a script that exists. This file is portable regression coverage only: it never executes
//! fuzz targets, native hosts or accessibility procedures and its report says so.
//!
//! Run: `cargo test -p ascii-package --test regression_corpus -- --nocapture`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};

use ascii_ipc::{Envelope, checked_body_len, decode_body};
use ascii_media::{ClipReadLimits, ClipReader, DecodeResources};
use ascii_package::{
    AssetInventory, ErrorKind, inspect_archive, validate_graph, validate_manifest,
    validate_portable_path, validate_scene,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Largest retained sample; anything bigger has not been minimized.
const MAX_FIXTURE_BYTES: usize = 1024;
/// Licenses a retained fixture may carry.
const ALLOWED_LICENSES: &[&str] = &["CC0-1.0"];
/// Hostile-input classes the corpus must keep covering.
const REQUIRED_KINDS: &[FixtureKind] = &[
    FixtureKind::ArchiveHeader,
    FixtureKind::ArchivePath,
    FixtureKind::ManifestDuplicateKey,
    FixtureKind::SceneGraph,
    FixtureKind::ClipArithmetic,
    FixtureKind::IpcEnvelope,
];

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "kebab-case")]
enum FixtureKind {
    ArchiveHeader,
    ArchivePath,
    ManifestDuplicateKey,
    SceneGraph,
    ClipArithmetic,
    IpcEnvelope,
}

/// One retained sample plus the metadata every retained sample must carry.
#[derive(Clone, Debug)]
struct RegressionFixture {
    id: String,
    kind: FixtureKind,
    bytes: Vec<u8>,
    declared_sha256: String,
    failure_category: String,
    reproducer: String,
    affected_version: String,
    owner: String,
    license: String,
    origin: String,
    minimized: bool,
}

/// Outcome of replaying a corpus. Never claims native, fuzz or accessibility execution.
#[derive(Debug, Default)]
struct RegressionReport {
    checked: usize,
    rejected_as_expected: usize,
    unexpectedly_accepted: Vec<String>,
    metadata_problems: Vec<String>,
    kinds_covered: BTreeSet<FixtureKind>,
    missing_kinds: Vec<FixtureKind>,
    /// Always zero: this corpus runs portable parsers in-process, nothing native.
    native_cases_executed: usize,
    /// Always zero: replay is not fuzzing, so it contributes no fuzz coverage.
    fuzz_iterations_executed: u64,
}

impl RegressionReport {
    fn is_clean(&self) -> bool {
        self.unexpectedly_accepted.is_empty()
            && self.metadata_problems.is_empty()
            && self.missing_kinds.is_empty()
            && self.rejected_as_expected == self.checked
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Returns the rejection reason, or `None` when the owning parser accepted the sample.
fn rejection(kind: FixtureKind, bytes: &[u8]) -> Option<String> {
    match kind {
        FixtureKind::ArchiveHeader => inspect_archive(&mut Cursor::new(bytes))
            .err()
            .map(|e| format!("{:?}", e.code)),
        FixtureKind::ArchivePath => validate_portable_path(bytes)
            .err()
            .map(|e| format!("{e:?}")),
        FixtureKind::ManifestDuplicateKey => validate_manifest(bytes, &AssetInventory::default())
            .err()
            .map(|e| format!("{:?}", e.kind)),
        FixtureKind::SceneGraph => match validate_scene(bytes) {
            Err(e) => Some(format!("{:?}", e.kind)),
            Ok(scene) => validate_graph(&scene).err().map(|e| format!("{e:?}")),
        },
        FixtureKind::ClipArithmetic => {
            let limits = ClipReadLimits {
                max_input_bytes: 1 << 20,
                resources: DecodeResources::new(1, 8 << 20),
                ..ClipReadLimits::default()
            };
            ClipReader::open(bytes, &limits, 1)
                .err()
                .map(|e| format!("{e:?}"))
        }
        FixtureKind::IpcEnvelope => {
            let Some(prefix) = bytes.first_chunk::<4>() else {
                return Some("short-prefix".into());
            };
            let body = &bytes[4..];
            match checked_body_len(*prefix) {
                Err(e) => Some(format!("{e:?}")),
                Ok(len) if len != body.len() => Some("length-mismatch".into()),
                Ok(_) => decode_body::<Envelope>(body)
                    .err()
                    .map(|e| format!("{e:?}")),
            }
        }
    }
}

/// Replays every fixture against its parser and audits its retention metadata.
fn validate_regression_corpus(fixtures: &[RegressionFixture]) -> RegressionReport {
    let mut report = RegressionReport::default();
    let mut ids = BTreeSet::new();
    for fixture in fixtures {
        report.checked += 1;
        report.kinds_covered.insert(fixture.kind);
        let id = &fixture.id;
        if !ids.insert(id.clone()) {
            report
                .metadata_problems
                .push(format!("{id}: duplicate fixture id"));
        }
        if rejection(fixture.kind, &fixture.bytes).is_some() {
            report.rejected_as_expected += 1;
        } else {
            report.unexpectedly_accepted.push(id.clone());
        }
        if sha256_hex(&fixture.bytes) != fixture.declared_sha256 {
            report
                .metadata_problems
                .push(format!("{id}: sha256 does not match the bytes"));
        }
        if fixture.bytes.len() > MAX_FIXTURE_BYTES || !fixture.minimized {
            report.metadata_problems.push(format!(
                "{id}: not minimized (limit {MAX_FIXTURE_BYTES} bytes)"
            ));
        }
        if !ALLOWED_LICENSES.contains(&fixture.license.as_str()) {
            report.metadata_problems.push(format!(
                "{id}: license {:?} is not allowed",
                fixture.license
            ));
        }
        if fixture.origin != "generated" {
            report.metadata_problems.push(format!(
                "{id}: only generated synthetic samples may be retained"
            ));
        }
        for (name, value) in [
            ("reproducer", &fixture.reproducer),
            ("failure_category", &fixture.failure_category),
            ("affected_version", &fixture.affected_version),
            ("owner", &fixture.owner),
        ] {
            if value.trim().is_empty() {
                report.metadata_problems.push(format!("{id}: empty {name}"));
            }
        }
    }
    report.missing_kinds = REQUIRED_KINDS
        .iter()
        .copied()
        .filter(|kind| !report.kinds_covered.contains(kind))
        .collect();
    report
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CorpusFile {
    schema_version: u32,
    #[allow(dead_code)]
    license_note: String,
    fixtures: Vec<CorpusEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CorpusEntry {
    id: String,
    kind: FixtureKind,
    file: String,
    bytes: usize,
    sha256: String,
    expected: String,
    failure_category: String,
    reproducer: String,
    affected_version: String,
    owner: String,
    license: String,
    origin: String,
    minimized: bool,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn corpus_dir() -> PathBuf {
    repo_root().join("tests/fixtures/ascii-package/regression")
}

fn load_corpus() -> Vec<RegressionFixture> {
    let dir = corpus_dir();
    let file: CorpusFile =
        serde_json::from_slice(&std::fs::read(dir.join("corpus.json")).unwrap()).unwrap();
    assert_eq!(file.schema_version, 1);
    file.fixtures
        .into_iter()
        .map(|entry| {
            assert_eq!(
                entry.expected, "rejected",
                "{}: only rejection samples are retained",
                entry.id
            );
            let bytes = std::fs::read(dir.join(&entry.file)).unwrap();
            assert_eq!(bytes.len(), entry.bytes, "{}: recorded length", entry.id);
            RegressionFixture {
                id: entry.id,
                kind: entry.kind,
                bytes,
                declared_sha256: entry.sha256,
                failure_category: entry.failure_category,
                reproducer: entry.reproducer,
                affected_version: entry.affected_version,
                owner: entry.owner,
                license: entry.license,
                origin: entry.origin,
                minimized: entry.minimized,
            }
        })
        .collect()
}

fn sample(id: &str, kind: FixtureKind, bytes: &[u8]) -> RegressionFixture {
    RegressionFixture {
        id: id.into(),
        kind,
        bytes: bytes.to_vec(),
        declared_sha256: sha256_hex(bytes),
        failure_category: "test".into(),
        reproducer: "test".into(),
        affected_version: "0.1.0".into(),
        owner: "quality".into(),
        license: "CC0-1.0".into(),
        origin: "generated".into(),
        minimized: true,
    }
}

#[test]
fn every_known_invalid_sample_stays_rejected() {
    let fixtures = load_corpus();
    let report = validate_regression_corpus(&fixtures);
    println!(
        "QA-002 corpus: checked={} rejected={} kinds={:?} native_cases_executed={} fuzz_iterations_executed={}",
        report.checked,
        report.rejected_as_expected,
        report.kinds_covered,
        report.native_cases_executed,
        report.fuzz_iterations_executed
    );
    for fixture in &fixtures {
        println!(
            "QA-002 fixture {} sha256={} reason={}",
            fixture.id,
            fixture.declared_sha256,
            rejection(fixture.kind, &fixture.bytes).unwrap_or_default()
        );
    }
    assert!(report.is_clean(), "{report:#?}");
    assert!(report.checked >= 40);
    assert_eq!(report.native_cases_executed, 0);
    assert_eq!(report.fuzz_iterations_executed, 0);
}

#[test]
fn corpus_directory_has_no_unlisted_or_missing_files() {
    let listed: BTreeSet<String> = {
        let file: CorpusFile =
            serde_json::from_slice(&std::fs::read(corpus_dir().join("corpus.json")).unwrap())
                .unwrap();
        file.fixtures.into_iter().map(|e| e.file).collect()
    };
    let on_disk: BTreeSet<String> = std::fs::read_dir(corpus_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".bin"))
        .collect();
    assert_eq!(
        listed, on_disk,
        "every retained sample must be listed with metadata"
    );
}

#[test]
fn validator_flags_an_accepted_sample() {
    // A well-formed portable path is accepted, so retaining it as "invalid" must be reported.
    let report =
        validate_regression_corpus(&[sample("ok-path", FixtureKind::ArchivePath, b"assets/a.png")]);
    assert_eq!(report.unexpectedly_accepted, ["ok-path"]);
    assert!(!report.is_clean());
}

#[test]
fn validator_flags_tampering_and_missing_metadata() {
    let mut tampered = sample("t", FixtureKind::ArchivePath, b"../x");
    tampered.declared_sha256 = sha256_hex(b"other");
    tampered.license = "proprietary".into();
    tampered.origin = "personal-media".into();
    tampered.owner = " ".into();
    tampered.reproducer.clear();
    tampered.bytes = vec![b'.'; MAX_FIXTURE_BYTES + 1];
    let report = validate_regression_corpus(&[tampered]);
    for needle in [
        "sha256",
        "not minimized",
        "license",
        "generated",
        "owner",
        "reproducer",
    ] {
        assert!(
            report.metadata_problems.iter().any(|p| p.contains(needle)),
            "missing {needle}: {:?}",
            report.metadata_problems
        );
    }
    let dup = validate_regression_corpus(&[
        sample("same", FixtureKind::ArchivePath, b"../x"),
        sample("same", FixtureKind::ArchivePath, b"../y"),
    ]);
    assert!(
        dup.metadata_problems
            .iter()
            .any(|p| p.contains("duplicate"))
    );
}

#[test]
fn validator_requires_every_hostile_input_class() {
    let report = validate_regression_corpus(&[sample("p", FixtureKind::ArchivePath, b"../x")]);
    assert_eq!(report.missing_kinds.len(), REQUIRED_KINDS.len() - 1);
    assert!(!report.is_clean());
    assert!(validate_regression_corpus(&[]).missing_kinds.len() == REQUIRED_KINDS.len());
}

#[test]
fn duplicate_manifest_keys_are_structural_rejections() {
    for fixture in load_corpus()
        .iter()
        .filter(|f| f.kind == FixtureKind::ManifestDuplicateKey)
    {
        let error = validate_manifest(&fixture.bytes, &AssetInventory::default()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Structural, "{}", fixture.id);
    }
}

/// Deterministic, bounded byte mutations of each hostile-input class must never panic. This is
/// a smoke test, not fuzzing: it runs a fixed number of cases and is reported as such.
#[test]
fn bounded_mutations_of_retained_samples_never_panic() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut cases = 0u32;
    for fixture in load_corpus() {
        for _ in 0..64 {
            let mut bytes = fixture.bytes.clone();
            if bytes.is_empty() {
                bytes.push(0);
            }
            for _ in 0..=(next() % 4) {
                let at = (next() as usize) % bytes.len();
                bytes[at] = (next() & 0xff) as u8;
            }
            if next() % 3 == 0 {
                bytes.truncate((next() as usize) % (bytes.len() + 1));
            }
            let _ = rejection(fixture.kind, &bytes);
            cases += 1;
        }
    }
    println!("QA-002 mutation smoke: {cases} bounded cases (not fuzz coverage)");
    assert!(cases >= 40 * 64);
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EcMap {
    schema_version: u32,
    note: String,
    scenarios: Vec<EcEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EcEntry {
    ec: String,
    evidence_issue: String,
    script: String,
    script_kind: String,
}

#[test]
fn all_120_edge_cases_map_to_one_evidence_issue_and_a_real_script() {
    let map: EcMap =
        serde_json::from_slice(&std::fs::read(corpus_dir().join("ec-evidence-map.json")).unwrap())
            .unwrap();
    assert_eq!(map.schema_version, 1);
    assert!(
        map.note.contains("not execution"),
        "the map must state that mapping is not execution"
    );
    // The IDs come from the edge-case matrix itself, not from the map.
    let matrix =
        std::fs::read_to_string(repo_root().join("docs/quality/edge-case-matrix.md")).unwrap();
    let matrix_ids: BTreeSet<String> = matrix
        .lines()
        .filter_map(|line| line.strip_prefix("| EC-"))
        .filter_map(|rest| rest.get(..3))
        .filter(|n| n.chars().all(|c| c.is_ascii_digit()))
        .map(|n| format!("EC-{n}"))
        .collect();
    assert_eq!(matrix_ids.len(), 120, "matrix must define EC-001..EC-120");

    let mut seen = BTreeSet::new();
    let mut per_issue: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for entry in &map.scenarios {
        assert!(seen.insert(entry.ec.as_str()), "{} mapped twice", entry.ec);
        assert!(
            matrix_ids.contains(&entry.ec),
            "{} is not in the matrix",
            entry.ec
        );
        assert!(
            entry.evidence_issue.starts_with("QA-1"),
            "{}: {}",
            entry.ec,
            entry.evidence_issue
        );
        assert!(
            ["automated-test", "manual-script"].contains(&entry.script_kind.as_str()),
            "{}: {}",
            entry.ec,
            entry.script_kind
        );
        let path = repo_root().join(&entry.script);
        assert!(
            path.is_file(),
            "{}: script {} does not exist",
            entry.ec,
            entry.script
        );
        let is_rust = entry.script.ends_with(".rs");
        assert_eq!(
            is_rust,
            entry.script_kind == "automated-test",
            "{}",
            entry.ec
        );
        per_issue
            .entry(&entry.evidence_issue)
            .or_default()
            .push(&entry.ec);
    }
    assert_eq!(seen.len(), 120);
    assert_eq!(
        seen.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>(),
        matrix_ids
    );
    // QA-101..QA-124 each own exactly five consecutive scenarios.
    assert_eq!(per_issue.len(), 24);
    for (issue, ecs) in &per_issue {
        let n: usize = issue[3..].trim_start_matches('-').parse().unwrap();
        let first = (n - 101) * 5 + 1;
        let expected: Vec<String> = (first..first + 5).map(|i| format!("EC-{i:03}")).collect();
        assert_eq!(
            ecs.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            expected,
            "{issue}"
        );
    }
    // A script must mention at least one of the scenarios it is the evidence for.
    for entry in &map.scenarios {
        let text = std::fs::read_to_string(repo_root().join(&entry.script)).unwrap();
        let n: usize = entry.evidence_issue[3..]
            .trim_start_matches('-')
            .parse()
            .unwrap();
        let first = (n - 101) * 5 + 1;
        assert!(
            (first..first + 5).any(|i| text.contains(&format!("EC-{i:03}"))),
            "{} does not mention any EC owned by {}",
            entry.script,
            entry.evidence_issue
        );
    }
}
