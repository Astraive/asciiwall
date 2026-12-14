use std::collections::BTreeMap;

use sha2::{Digest, Sha256};
use xtask::release::*;

const H: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn art(path: &str, role: Role, platform: Option<&str>) -> Artifact {
    Artifact {
        path: path.into(),
        role,
        platform: platform.map(Into::into),
        bytes: 10,
        sha256: H.into(),
    }
}

fn ev() -> Evidence {
    Evidence {
        passed: true,
        reference: "tests/evidence/x.json".into(),
        sha256: H.into(),
    }
}

fn base() -> ReleaseManifest {
    ReleaseManifest {
        schema_version: SCHEMA_VERSION,
        channel: Channel::Development,
        version: "0.1.0-beta.1".into(),
        source_revision: "b".repeat(40),
        source_date_epoch: 1_700_000_000,
        toolchain: Toolchain {
            rustc: "rustc 1.100.0 (abc 2026-01-01)".into(),
            cargo: "cargo 1.100.0".into(),
        },
        targets: vec!["x86_64-pc-windows-msvc".into()],
        features: vec!["default".into()],
        native_build: BTreeMap::from([("msvc".into(), "14.44.0".into())]),
        helpers: BTreeMap::from([("media-worker".into(), "0.1.0".into())]),
        codecs: vec![CodecDependency {
            name: "ffmpeg".into(),
            version: "7.1.0".into(),
            source_pin: H.into(),
            reviewed: true,
        }],
        contracts: ContractVersions {
            schema: "1.0.0".into(),
            config: "1.0.0".into(),
            ipc: "1.0.0".into(),
            package: "1.0.0".into(),
            scene: "1.0.0".into(),
            clip: "1.0.0".into(),
        },
        clip_versions: vec!["1.0.0".into()],
        artifacts: vec![
            art("bin/asciiwall.exe", Role::Controller, None),
            art("bin/host-windows.exe", Role::NativeHost, Some("windows")),
            art("bin/media-worker.exe", Role::MediaWorker, None),
            art("bin/asciiwall-cli.exe", Role::Cli, None),
            art("scenes/default.scene", Role::Scenes, None),
            art("fonts/mono.ttf", Role::Fonts, None),
            art("NOTICES.txt", Role::Notices, None),
        ],
        advertised_platforms: vec!["windows".into()],
        platform_receipts: vec![PlatformReceipt {
            platform: "windows".into(),
            package_sha256: H.into(),
            signed: true,
            notarization_required: false,
            notarized: false,
        }],
        gates: Gates {
            h02_confinement: ev(),
            h04_accessibility: ev(),
            h05_diagnostics: ev(),
            p08_cli: ev(),
        },
        smoke: SmokeRuns {
            offline_launch_import_play_export: ev(),
            startup_update_uninstall: ev(),
            removed_only_owned: true,
            preserved_originals_and_wallpaper: true,
        },
        recovery: RecoveryPolicy {
            last_known_valid_version: "0.0.9".into(),
            last_known_valid_sha256: H.into(),
            downgrade_tested: true,
            read_only_policy_documented: true,
        },
        publication: Publication {
            changelog: "CHANGELOG.md".into(),
            verification_instructions: "docs/release-process.md".into(),
            provenance: "provenance.json".into(),
        },
        signature: None,
        raw_sha256: None,
    }
}

fn release_signed() -> (ReleaseManifest, Vec<u8>) {
    let mut m = base();
    m.channel = Channel::Release;
    let raw = serde_json::to_vec(&m).unwrap();
    let digest: String = Sha256::digest(&raw)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    // The signed digest cannot cover itself, so the signature lives in a detached record
    // that is merged after hashing: model that by hashing the unsigned bytes.
    m.signature = Some(Signature {
        signer: "release-key-1".into(),
        signed_manifest_sha256: digest,
    });
    (m, raw)
}

fn with_raw(mut m: ReleaseManifest, raw: &[u8]) -> ReleaseManifest {
    m.raw_sha256 = Some(
        Sha256::digest(raw)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    );
    m
}

#[test]
fn development_manifest_is_labelled_development_and_never_promotes_support() {
    let r = verify_release(&base()).unwrap();
    assert_eq!(r.label, "development");
    assert!(!r.release_eligible);
    assert!(!r.support_promotion);
    assert_eq!(r.artifact_count, 7);
    assert_eq!(r.total_bytes, 70);
}

#[test]
fn signed_release_with_matching_bytes_verifies() {
    let (m, raw) = release_signed();
    let m = with_raw(m, &raw);
    let r = verify_release(&m).unwrap();
    assert!(r.release_eligible);
    assert_eq!(r.label, "release");
}

#[test]
fn mismatched_manifest_bytes_are_rejected() {
    let (m, _) = release_signed();
    let m = with_raw(m, b"tampered");
    assert_eq!(verify_release(&m), Err(Error::ManifestSignatureMismatch));
}

#[test]
fn release_without_signature_or_bytes_digest_is_rejected() {
    let mut m = base();
    m.channel = Channel::Release;
    assert_eq!(verify_release(&m), Err(Error::MissingSignature));
    let (m, _) = release_signed();
    assert_eq!(verify_release(&m), Err(Error::ManifestSignatureMismatch));
}

#[test]
fn from_bytes_records_digest_and_bounds_input() {
    let raw = serde_json::to_vec(&base()).unwrap();
    let parsed = ReleaseManifest::from_bytes(&raw).unwrap();
    assert!(parsed.raw_sha256.is_some());
    assert!(matches!(
        ReleaseManifest::from_bytes(b"{"),
        Err(Error::Malformed(_))
    ));
    let huge = vec![b' '; MAX_MANIFEST_BYTES + 1];
    assert!(matches!(
        ReleaseManifest::from_bytes(&huge),
        Err(Error::Malformed(_))
    ));
}

#[test]
fn missing_required_components_are_rejected() {
    for role in [
        Role::Controller,
        Role::NativeHost,
        Role::MediaWorker,
        Role::Cli,
        Role::Scenes,
        Role::Fonts,
        Role::Notices,
    ] {
        let mut m = base();
        m.artifacts.retain(|a| a.role != role);
        assert!(
            matches!(verify_release(&m), Err(Error::MissingComponent(_))),
            "{role:?}"
        );
    }
}

#[test]
fn mutable_references_are_rejected() {
    let mut m = base();
    m.source_revision = "main".into();
    assert!(matches!(
        verify_release(&m),
        Err(Error::MutableReference { .. })
    ));
    for bad in ["latest", "^1.2.3", "1.*", "1.2", ">=1.0.0", "main"] {
        let mut m = base();
        m.native_build.insert("msvc".into(), bad.into());
        assert!(
            matches!(verify_release(&m), Err(Error::MutableReference { .. })),
            "{bad}"
        );
        let mut m = base();
        m.codecs[0].version = bad.into();
        assert!(
            matches!(verify_release(&m), Err(Error::MutableReference { .. })),
            "{bad}"
        );
    }
    let mut m = base();
    m.codecs[0].source_pin = "refs/heads/main".into();
    assert!(matches!(
        verify_release(&m),
        Err(Error::MutableReference { .. })
    ));
    let mut m = base();
    m.toolchain.rustc = "rustc stable".into();
    assert!(matches!(
        verify_release(&m),
        Err(Error::MutableReference { .. })
    ));
}

#[test]
fn unreviewed_codec_is_rejected() {
    let mut m = base();
    m.codecs[0].reviewed = false;
    assert!(matches!(
        verify_release(&m),
        Err(Error::MissingComponent(_))
    ));
}

#[test]
fn bad_artifact_entries_are_rejected() {
    for path in ["../evil", "/abs", "a\\b", "C:/x", "a/../b", ""] {
        let mut m = base();
        m.artifacts[0].path = path.into();
        assert!(
            matches!(verify_release(&m), Err(Error::InvalidArtifact { .. })),
            "{path:?}"
        );
    }
    let mut m = base();
    m.artifacts[0].sha256 = "ABC".into();
    assert!(matches!(
        verify_release(&m),
        Err(Error::InvalidArtifact { .. })
    ));
    let mut m = base();
    m.artifacts[1].path = m.artifacts[0].path.to_uppercase();
    assert!(matches!(
        verify_release(&m),
        Err(Error::InvalidArtifact { .. })
    ));
    let mut m = base();
    m.artifacts[0].bytes = 0;
    assert!(matches!(
        verify_release(&m),
        Err(Error::InvalidArtifact { .. })
    ));
}

#[test]
fn each_required_gate_and_smoke_run_must_pass() {
    type Edit = fn(&mut ReleaseManifest);
    let gates: [Edit; 4] = [
        |m| m.gates.h02_confinement.passed = false,
        |m| m.gates.h04_accessibility.reference.clear(),
        |m| m.gates.h05_diagnostics.sha256 = "x".into(),
        |m| m.gates.p08_cli.passed = false,
    ];
    for edit in gates {
        let mut m = base();
        edit(&mut m);
        assert!(matches!(verify_release(&m), Err(Error::GateNotPassed(_))));
    }
    let smokes: [Edit; 4] = [
        |m| m.smoke.offline_launch_import_play_export.passed = false,
        |m| m.smoke.startup_update_uninstall.passed = false,
        |m| m.smoke.removed_only_owned = false,
        |m| m.smoke.preserved_originals_and_wallpaper = false,
    ];
    for edit in smokes {
        let mut m = base();
        edit(&mut m);
        assert!(matches!(verify_release(&m), Err(Error::SmokeNotPassed(_))));
    }
}

#[test]
fn platform_receipts_only_required_for_advertised_platforms() {
    // An extra experimental platform that is not advertised needs no receipt or host.
    let mut m = base();
    m.artifacts.push(art(
        "bin/host-experimental",
        Role::NativeHost,
        Some("experimental"),
    ));
    assert!(verify_release(&m).is_ok());

    // Advertising a platform requires its host, and in release, its signed receipt.
    let mut m = base();
    m.advertised_platforms.push("other".into());
    assert!(matches!(
        verify_release(&m),
        Err(Error::MissingComponent(_))
    ));
    let (mut m, raw) = release_signed();
    m.platform_receipts[0].signed = false;
    let m = with_raw(m, &raw);
    assert!(matches!(
        verify_release(&m),
        Err(Error::MissingPlatformReceipt { .. })
    ));
    let (mut m, raw) = release_signed();
    m.platform_receipts.clear();
    let m = with_raw(m, &raw);
    assert!(matches!(
        verify_release(&m),
        Err(Error::MissingPlatformReceipt { .. })
    ));
    let (mut m, raw) = release_signed();
    m.platform_receipts[0].notarization_required = true;
    let m = with_raw(m, &raw);
    assert!(matches!(
        verify_release(&m),
        Err(Error::MissingPlatformReceipt { .. })
    ));
}

#[test]
fn recovery_and_publication_policy_required() {
    type Edit = fn(&mut ReleaseManifest);
    let edits: [Edit; 5] = [
        |m| m.recovery.downgrade_tested = false,
        |m| m.recovery.read_only_policy_documented = false,
        |m| m.recovery.last_known_valid_sha256 = "bad".into(),
        |m| m.publication.changelog.clear(),
        |m| m.publication.verification_instructions = " ".into(),
    ];
    for edit in edits {
        let mut m = base();
        edit(&mut m);
        assert!(matches!(verify_release(&m), Err(Error::MissingPolicy(_))));
    }
    let mut m = base();
    m.publication.provenance.clear();
    assert!(matches!(verify_release(&m), Err(Error::MissingPolicy(_))));
}

#[test]
fn unsupported_schema_rejected() {
    let mut m = base();
    m.schema_version = 99;
    assert_eq!(verify_release(&m), Err(Error::UnsupportedSchema(99)));
}

#[test]
fn on_disk_inventory_detects_modified_missing_and_extra_files() {
    let dir = std::env::temp_dir().join(format!("rel006-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let data = b"hello";
    let digest: String = Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut m = base();
    m.artifacts = vec![Artifact {
        path: "bin/a.exe".into(),
        role: Role::Controller,
        platform: None,
        bytes: 5,
        sha256: digest,
    }];
    std::fs::write(dir.join("bin/a.exe"), data).unwrap();
    assert!(verify_artifacts_on_disk(&m, &dir).is_ok());

    std::fs::write(dir.join("extra.txt"), b"x").unwrap();
    assert!(matches!(
        verify_artifacts_on_disk(&m, &dir),
        Err(Error::ArtifactMismatch { .. })
    ));
    std::fs::remove_file(dir.join("extra.txt")).unwrap();

    std::fs::write(dir.join("bin/a.exe"), b"HELLO").unwrap();
    assert!(matches!(
        verify_artifacts_on_disk(&m, &dir),
        Err(Error::ArtifactMismatch { .. })
    ));

    std::fs::remove_file(dir.join("bin/a.exe")).unwrap();
    assert!(matches!(
        verify_artifacts_on_disk(&m, &dir),
        Err(Error::ArtifactMismatch { .. })
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

/// REL-006: the detached Ed25519 signature over the exact manifest bytes is verified
/// cryptographically against a pinned public key.
mod detached_signature {
    use super::*;
    use xtask::signing::{SigningError, public_key, sign_detached, verify_release_signed};

    fn release_bytes() -> Vec<u8> {
        let mut m = base();
        m.channel = Channel::Release;
        serde_json::to_vec(&m).unwrap()
    }

    #[test]
    fn release_manifest_with_valid_detached_signature_is_release_eligible() {
        let secret = [11_u8; 32];
        let raw = release_bytes();
        let sig = sign_detached(&raw, &secret);
        let receipt = verify_release_signed(&raw, &sig, &public_key(&secret)).unwrap();
        assert!(receipt.signature_verified && receipt.release_eligible);
        assert_eq!(receipt.label, "release");
        assert!(!receipt.support_promotion);
    }

    #[test]
    fn altered_bytes_or_another_key_are_rejected() {
        let secret = [11_u8; 32];
        let raw = release_bytes();
        let sig = sign_detached(&raw, &secret);
        let mut altered = raw.clone();
        altered.push(b' ');
        assert_eq!(
            verify_release_signed(&altered, &sig, &public_key(&secret)).unwrap_err(),
            SigningError::BadSignature
        );
        assert_eq!(
            verify_release_signed(&raw, &sig, &public_key(&[12_u8; 32])).unwrap_err(),
            SigningError::BadSignature
        );
        assert_eq!(
            verify_release_signed(&raw, b"not a signature", &public_key(&secret)).unwrap_err(),
            SigningError::MalformedSignature
        );
    }

    #[test]
    fn signed_development_manifest_stays_development() {
        let secret = [13_u8; 32];
        let raw = serde_json::to_vec(&base()).unwrap();
        let receipt =
            verify_release_signed(&raw, &sign_detached(&raw, &secret), &public_key(&secret))
                .unwrap();
        assert!(receipt.signature_verified);
        assert!(!receipt.release_eligible);
        assert_eq!(receipt.label, "development");
    }

    #[test]
    fn policy_failures_still_reject_a_validly_signed_manifest() {
        let secret = [14_u8; 32];
        let mut m = base();
        m.channel = Channel::Release;
        m.gates.h02_confinement.passed = false;
        let raw = serde_json::to_vec(&m).unwrap();
        assert!(matches!(
            verify_release_signed(&raw, &sign_detached(&raw, &secret), &public_key(&secret)),
            Err(SigningError::Release(_))
        ));
    }
}
