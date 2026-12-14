//! REL-008 incident handling and emergency-release rehearsal (nonproduction namespace only).
//! All keys are deterministic test seeds; none is, or derives from, a production key.

use std::fs;
use std::path::PathBuf;

use ed25519_dalek::SigningKey;
use sha2::{Digest, Sha256};
use xtask::incident::*;
use xtask::update::{SignatureState, apply_update, rollback_binary, sha256_file};

fn sha(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("asciiwall-rel008-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const V1: &[u8] = b"synthetic asciiwall v1";
const V2: &[u8] = b"synthetic asciiwall v2 (vulnerable)";
const V3: &[u8] = b"synthetic asciiwall v3 (fixed)";

fn aref(v: &str, b: &[u8]) -> ArtifactRef {
    ArtifactRef {
        version: v.into(),
        sha256: sha(b),
    }
}

fn advisory(seq: u64, ns: Namespace, revoked: &[&str]) -> Advisory {
    Advisory {
        id: format!("ASCIIWALL-TEST-{seq:04}"),
        namespace: ns,
        sequence: seq,
        summary: "synthetic nonproduction advisory".into(),
        affected: vec![aref("2.0.0", V2)],
        last_valid: Some(aref("1.0.0", V1)),
        fixed: Some(aref("2.0.1", V3)),
        revoked_key_ids: revoked.iter().map(|s| s.to_string()).collect(),
        compatibility: "config and libraries unchanged between 1.0.0, 2.0.0 and 2.0.1".into(),
    }
}

fn store() -> TrustStore {
    let mut t = TrustStore::new(Namespace::Nonproduction, 2);
    t.trust_publisher("pub-1", key(1).verifying_key());
    t.trust_approver("appr-a", key(10).verifying_key());
    t.trust_approver("appr-b", key(11).verifying_key());
    t
}

fn sign(adv: &Advisory, publisher: (&str, u8), approvers: &[(&str, u8)]) -> SignedAdvisory {
    let payload = adv.to_bytes();
    SignedAdvisory {
        publisher: endorse(publisher.0, &key(publisher.1), &payload),
        approvals: approvers
            .iter()
            .map(|(id, s)| endorse(id, &key(*s), &payload))
            .collect(),
        payload,
    }
}

const APPROVERS: &[(&str, u8)] = &[("appr-a", 10), ("appr-b", 11)];

#[test]
fn accepts_properly_signed_and_approved_advisory() {
    let mut t = store();
    let adv = advisory(1, Namespace::Nonproduction, &[]);
    let got = t.accept(&sign(&adv, ("pub-1", 1), APPROVERS)).unwrap();
    assert_eq!(got, adv);
    assert_eq!(t.last_sequence(), 1);
}

#[test]
fn rejects_tampered_payload_missing_approvals_and_unknown_keys() {
    let mut t = store();
    let adv = advisory(1, Namespace::Nonproduction, &[]);
    let mut s = sign(&adv, ("pub-1", 1), APPROVERS);
    s.payload.push(b' ');
    assert!(matches!(t.accept(&s), Err(AdvisoryError::BadSignature(_))));

    let one = sign(&adv, ("pub-1", 1), &APPROVERS[..1]);
    assert_eq!(
        t.accept(&one),
        Err(AdvisoryError::InsufficientApprovals {
            required: 2,
            valid: 1
        })
    );
    // The same approver twice, or the publisher posing as an approver, does not count twice.
    let dup = sign(&adv, ("pub-1", 1), &[("appr-a", 10), ("appr-a", 10)]);
    assert!(matches!(
        t.accept(&dup),
        Err(AdvisoryError::InsufficientApprovals { valid: 1, .. })
    ));
    let self_approved = sign(&adv, ("pub-1", 1), &[("pub-1", 1), ("appr-a", 10)]);
    assert!(matches!(
        t.accept(&self_approved),
        Err(AdvisoryError::InsufficientApprovals { valid: 1, .. })
    ));

    let rogue = sign(&adv, ("pub-rogue", 99), APPROVERS);
    assert!(matches!(
        t.accept(&rogue),
        Err(AdvisoryError::UnknownKey(_))
    ));
    assert_eq!(
        t.last_sequence(),
        0,
        "failed verification leaves the store unchanged"
    );
}

#[test]
fn production_advisory_is_not_accepted_in_nonproduction_namespace() {
    let mut t = store();
    let adv = advisory(1, Namespace::Production, &[]);
    assert_eq!(
        t.accept(&sign(&adv, ("pub-1", 1), APPROVERS)),
        Err(AdvisoryError::WrongNamespace {
            expected: Namespace::Nonproduction,
            found: Namespace::Production
        })
    );
}

#[test]
fn replayed_or_stale_advisory_is_rejected() {
    let mut t = store();
    t.accept(&sign(
        &advisory(5, Namespace::Nonproduction, &[]),
        ("pub-1", 1),
        APPROVERS,
    ))
    .unwrap();
    for seq in [5, 4] {
        let s = sign(
            &advisory(seq, Namespace::Nonproduction, &[]),
            ("pub-1", 1),
            APPROVERS,
        );
        assert_eq!(
            t.accept(&s),
            Err(AdvisoryError::Replay { last: 5, got: seq })
        );
    }
}

#[test]
fn rejects_bad_hashes_and_oversized_advisories() {
    let mut t = store();
    let mut adv = advisory(1, Namespace::Nonproduction, &[]);
    adv.affected[0].sha256 = "NOT-A-HASH".into();
    assert!(matches!(
        t.accept(&sign(&adv, ("pub-1", 1), APPROVERS)),
        Err(AdvisoryError::InvalidField(_))
    ));
    let mut big = advisory(1, Namespace::Nonproduction, &[]);
    big.summary = "x".repeat(MAX_ADVISORY_BYTES);
    assert!(matches!(
        t.accept(&sign(&big, ("pub-1", 1), APPROVERS)),
        Err(AdvisoryError::TooLarge(_))
    ));
}

#[test]
fn offline_install_never_claims_safety() {
    let feed = AdvisoryFeed::new();
    assert_eq!(feed.warning_for(&sha(V2)), PackageWarning::Unknown);
    assert!(PackageWarning::Unknown.explanation().contains("offline"));

    let mut t = store();
    let mut feed = AdvisoryFeed::new();
    feed.apply(
        t.accept(&sign(
            &advisory(1, Namespace::Nonproduction, &[]),
            ("pub-1", 1),
            APPROVERS,
        ))
        .unwrap(),
    );
    assert!(matches!(
        feed.warning_for(&sha(V2)),
        PackageWarning::Dangerous { .. }
    ));
    let clean = feed.warning_for(&sha(b"other"));
    assert_eq!(clean, PackageWarning::NoKnownAdvisory);
    assert!(clean.explanation().contains("not proof"));
}

#[test]
fn incident_log_is_bounded_and_refuses_media_and_secrets() {
    let mut log = IncidentLog::new();
    assert!(
        log.record("holiday.mp4 bytes", Attachment::UserMedia)
            .is_err()
    );
    assert!(log.record("signing key", Attachment::Secret).is_err());
    assert!(log.is_empty());
    for i in 0..(MAX_LOG_ENTRIES + 10) {
        log.record(&format!("entry {i}"), Attachment::Text).unwrap();
    }
    assert_eq!(log.len(), MAX_LOG_ENTRIES);
    assert_eq!(log.dropped, 10);
    assert_eq!(log.entries().next().unwrap(), "entry 10");
    let long = "é".repeat(MAX_LOG_ENTRY_BYTES);
    log.record(&long, Attachment::Text).unwrap();
    let last = log.entries().last().unwrap();
    assert!(last.len() <= MAX_LOG_ENTRY_BYTES && last.chars().all(|c| c == 'é'));
}

/// End-to-end rehearsal: vulnerable v2 is installed, publisher key pub-1 is compromised.
#[test]
fn emergency_patch_rotate_publish_and_rollback_rehearsal() {
    let d = Dir::new("rehearsal");
    let exe = d.0.join("asciiwall.exe");
    let cand = d.0.join("candidate.exe");

    // Install v1 then v2 (vulnerable); v1 is preserved as .prev.
    fs::write(&exe, V1).unwrap();
    fs::write(&cand, V2).unwrap();
    apply_update(&exe, &cand, &sha(V2), SignatureState::Verified, None).unwrap();

    let mut trust = store();
    let mut feed = AdvisoryFeed::new();
    let mut log = IncidentLog::new();

    // 1. Advisory #1 (signed by pub-1, approved by two approvers) marks v2 affected by hash.
    let adv1 = trust
        .accept(&sign(
            &advisory(1, Namespace::Nonproduction, &[]),
            ("pub-1", 1),
            APPROVERS,
        ))
        .unwrap();
    feed.apply(adv1.clone());
    assert!(matches!(
        feed.warning_for(&sha256_file(&exe).unwrap()),
        PackageWarning::Dangerous { .. }
    ));
    log.record(
        "advisory 1 applied: installed hash is affected",
        Attachment::Text,
    )
    .unwrap();

    // 2. pub-1 is declared compromised: rotate to pub-2 (trusted out of band by the approvers),
    // and publish advisory #2 signed by the new key, revoking pub-1.
    trust.trust_publisher("pub-2", key(2).verifying_key());
    let adv2 = trust
        .accept(&sign(
            &advisory(2, Namespace::Nonproduction, &["pub-1"]),
            ("pub-2", 2),
            APPROVERS,
        ))
        .unwrap();
    feed.apply(adv2.clone());
    assert!(trust.is_revoked("pub-1"));
    // The compromised key can no longer publish, even with valid approvals and a newer sequence.
    let forged = sign(
        &advisory(3, Namespace::Nonproduction, &[]),
        ("pub-1", 1),
        APPROVERS,
    );
    assert_eq!(
        trust.accept(&forged),
        Err(AdvisoryError::RevokedKey("pub-1".into()))
    );
    log.record("pub-1 revoked; pub-2 active", Attachment::Text)
        .unwrap();

    // 3. Roll back to the advisory's last valid binary, verified by hash.
    let last_valid = adv2.last_valid.clone().unwrap();
    rollback_binary(&exe, &last_valid.sha256).unwrap();
    assert_eq!(sha256_file(&exe).unwrap(), sha(V1));

    // 4. Issue the emergency fix. An unverified signature is refused and leaves v1 in place.
    let fixed = adv2.fixed.clone().unwrap();
    fs::write(&cand, V3).unwrap();
    assert!(apply_update(&exe, &cand, &fixed.sha256, SignatureState::Invalid, None).is_err());
    assert_eq!(sha256_file(&exe).unwrap(), sha(V1));
    apply_update(&exe, &cand, &fixed.sha256, SignatureState::Verified, None).unwrap();
    assert_eq!(sha256_file(&exe).unwrap(), fixed.sha256);
    assert_eq!(
        feed.warning_for(&fixed.sha256),
        PackageWarning::NoKnownAdvisory
    );

    // 5. Rollback of the emergency artifact restores the last valid binary again.
    rollback_binary(&exe, &last_valid.sha256).unwrap();
    assert_eq!(sha256_file(&exe).unwrap(), last_valid.sha256);

    // Receipt facts: every hash is verifiable and no secret or media entered the log.
    assert!(log.entries().all(|e| !e.contains("key bytes")));
    assert_eq!(adv2.affected[0].sha256, sha(V2));
    assert!(!adv2.compatibility.is_empty());
}
