//! LIBAPP-006: persisted trust state, freshness status and advanced recovery.
//! Nonproduction namespace and throwaway keys only; no network, no secrets.
use std::fs;
use std::path::PathBuf;

use ascii_library::{
    CATALOG_DOMAIN_SEPARATOR, CatalogStatus, Envelope, ErrorCode as Code, LoadedTrust,
    MAX_RECOVERY_WINDOW_SECONDS, MAX_TRUST_STATE_BYTES, RecoveryKind, RecoveryRequest,
    RootedCatalog, TRUST_ROOT_DOMAIN_SEPARATOR, TRUST_STATE_FILE, TrustRoot, TrustStateStore,
    verify_catalog_with_root,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const NAMESPACE: &str = "org.asciiwall.nonproduction.state";
const CATALOG_ID: &str = "org.asciiwall.state";
const OTHER_ID: &str = "org.asciiwall.state.other";
const ORIGIN: &str = "https://downloads.state.test";
const PACKAGE_ID: &str = "org.asciiwall.state.aurora";
const DAY: i64 = 86_400;
/// 2026-11-11T00:00:00Z
const T0: i64 = 1_794_355_200;
const REASON: &str = "Offline on a train; installing a wallpaper already reviewed.";

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn utc(seconds: i64) -> String {
    let days = seconds.div_euclid(DAY);
    let time = seconds.rem_euclid(DAY);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}

fn envelope(key_id: &str, key: &SigningKey, domain: &[u8], bytes: &[u8]) -> Envelope {
    Envelope {
        scheme: "ed25519".into(),
        key_id: key_id.into(),
        signature: STANDARD.encode(key.sign(&[domain, bytes].concat()).to_bytes()),
    }
}

fn root_signatures(bytes: &[u8], signers: &[(&str, &SigningKey)]) -> Vec<u8> {
    let signatures: Vec<Value> = signers
        .iter()
        .map(|(id, key)| {
            let e = envelope(id, key, TRUST_ROOT_DOMAIN_SEPARATOR, bytes);
            json!({ "scheme": e.scheme, "key_id": e.key_id, "signature": e.signature })
        })
        .collect();
    serde_json::to_vec(&json!({ "signatures": signatures })).unwrap()
}

fn key_json(id: &str, key: &SigningKey) -> Value {
    json!({
        "key_id": id,
        "scheme": "ed25519",
        "public_key": STANDARD.encode(key.verifying_key().to_bytes()),
    })
}

struct Keys {
    root_a: SigningKey,
    root_b: SigningKey,
    root_c: SigningKey,
    catalog_1: SigningKey,
    catalog_2: SigningKey,
    attacker: SigningKey,
}

fn keys() -> Keys {
    Keys {
        root_a: key(0xa1),
        root_b: key(0xb2),
        root_c: key(0xc3),
        catalog_1: key(0x11),
        catalog_2: key(0x22),
        attacker: key(0xee),
    }
}

fn root_bytes(
    keys: &Keys,
    version: u64,
    issued: i64,
    catalog: (&str, &SigningKey),
    revoked: &[&str],
) -> Vec<u8> {
    serde_json::to_vec_pretty(&json!({
        "trust_root_version": "1.0",
        "namespace": NAMESPACE,
        "version": version,
        "issued_at": utc(issued),
        "expires_at": utc(issued + 365 * DAY),
        "catalog_ids": [CATALOG_ID, OTHER_ID],
        "root_keys": [
            key_json("root-a", &keys.root_a),
            key_json("root-b", &keys.root_b),
            key_json("root-c", &keys.root_c),
        ],
        "root_threshold": 2,
        "catalog_keys": [key_json(catalog.0, catalog.1)],
        "revoked_key_ids": revoked,
        "allowed_origins": [ORIGIN],
    }))
    .unwrap()
}

fn pinned(keys: &Keys) -> TrustRoot {
    let bytes = root_bytes(keys, 1, T0, ("catalog-1", &keys.catalog_1), &[]);
    let signatures = root_signatures(
        &bytes,
        &[("root-a", &keys.root_a), ("root-b", &keys.root_b)],
    );
    TrustRoot::load_pinned(&bytes, &signatures, NAMESPACE, T0 + 1).unwrap()
}

/// Root v2: revokes `catalog-1`, enrols `catalog-2`; same catalog IDs.
fn v2(keys: &Keys, issued: i64) -> (Vec<u8>, Vec<u8>) {
    let bytes = root_bytes(
        keys,
        2,
        issued,
        ("catalog-2", &keys.catalog_2),
        &["catalog-1"],
    );
    let signatures = root_signatures(
        &bytes,
        &[("root-a", &keys.root_a), ("root-b", &keys.root_b)],
    );
    (bytes, signatures)
}

fn package(name: &str) -> Value {
    let bytes = format!("synthetic package {name}").into_bytes();
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    json!({
        "id": format!("org.asciiwall.state.{name}"),
        "version": "1.0.0",
        "name": format!("State {name}"),
        "summary": "Synthetic LIBAPP-006 entry.",
        "source_kind": "scene",
        "license": "CC0-1.0",
        "authors": ["LIBAPP-006 tests"],
        "tags": ["state"],
        "engine_min_version": "0.1.0",
        "features_required": ["scene-v1"],
        "capabilities_required": [],
        "capabilities_optional": [],
        "package": {
            "url": format!("{ORIGIN}/packages/{name}.asciiwall"),
            "sha256": hash,
            "size": bytes.len(),
        },
    })
}

/// 8-day catalog `sequence` published at `published`.
fn catalog(sequence: u64, published: i64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "catalog_version": "1.0",
        "catalog_id": CATALOG_ID,
        "sequence": sequence,
        "published_at": utc(published),
        "expires_at": utc(published + 8 * DAY),
        "entries": [package("aurora")],
    }))
    .unwrap()
}

fn sign(key_id: &str, key: &SigningKey, bytes: &[u8]) -> Envelope {
    envelope(key_id, key, CATALOG_DOMAIN_SEPARATOR, bytes)
}

fn verify(
    loaded: &LoadedTrust,
    bytes: &[u8],
    envelope: &Envelope,
    now: i64,
) -> Result<RootedCatalog, Code> {
    verify_catalog_with_root(loaded.root(), loaded.catalogs(), bytes, envelope, now)
        .map_err(|error| error.code)
}

fn signed(
    keys: &Keys,
    loaded: &LoadedTrust,
    bytes: &[u8],
    now: i64,
) -> Result<RootedCatalog, Code> {
    verify(
        loaded,
        bytes,
        &sign("catalog-1", &keys.catalog_1, bytes),
        now,
    )
}

struct Env {
    dir: PathBuf,
    state: TrustStateStore,
    library: PathBuf,
    cache: PathBuf,
}

fn env(name: &str) -> Env {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("libapp006-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("library")).unwrap();
    fs::create_dir_all(dir.join("cache")).unwrap();
    fs::write(
        dir.join("library").join("aurora.asciiwall"),
        b"installed art",
    )
    .unwrap();
    Env {
        state: TrustStateStore::new(dir.join("state")),
        library: dir.join("library"),
        cache: dir.join("cache"),
        dir,
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn library_intact(env: &Env) {
    assert_eq!(
        fs::read(env.library.join("aurora.asciiwall")).unwrap(),
        b"installed art",
        "installed artwork was modified"
    );
    assert_eq!(fs::read_dir(&env.library).unwrap().count(), 1);
}

fn state_bytes(env: &Env) -> Vec<u8> {
    fs::read(env.state.path()).unwrap()
}

fn commit_first(keys: &Keys, env: &Env, sequence: u64, published: i64) -> LoadedTrust {
    let mut loaded = env.state.load(&pinned(keys)).unwrap();
    let bytes = catalog(sequence, published);
    let rooted = signed(keys, &loaded, &bytes, published + 60).unwrap();
    env.state.commit_catalog(&mut loaded, &rooted).unwrap();
    loaded
}

fn request(kind: RecoveryKind, catalog_id: &str, seconds: i64) -> RecoveryRequest {
    RecoveryRequest {
        kind,
        catalog_id: catalog_id.into(),
        reason: REASON.into(),
        duration_seconds: seconds,
    }
}

#[test]
fn lifecycle_accepted_sequence_survives_restart_cache_deletion_and_rotation() {
    let keys = keys();
    let env = env("survive");
    let first = env.state.load(&pinned(&keys)).unwrap();
    assert_eq!(first.generation(), 0, "first run starts empty");
    assert!(!env.state.path().exists());

    let loaded = commit_first(&keys, &env, 5, T0);
    assert_eq!(loaded.generation(), 1);
    assert_eq!(loaded.catalogs().accepted_sequence(CATALOG_ID), Some(5));

    // A cached catalog is replaced and then deleted: the floor is unaffected.
    fs::write(env.cache.join("catalog.json"), catalog(5, T0)).unwrap();
    fs::remove_dir_all(&env.cache).unwrap();

    // Restart: a new store and load see the same floor.
    let mut loaded = TrustStateStore::new(env.dir.join("state"))
        .load(&pinned(&keys))
        .unwrap();
    assert_eq!(loaded.catalogs().accepted_sequence(CATALOG_ID), Some(5));
    let lower = catalog(4, T0 + 10);
    assert_eq!(
        signed(&keys, &loaded, &lower, T0 + 70).unwrap_err(),
        Code::Rollback
    );
    let rewritten = catalog(5, T0 + 10);
    assert_eq!(
        signed(&keys, &loaded, &rewritten, T0 + 70).unwrap_err(),
        Code::SequenceReuse,
        "same sequence, changed bytes"
    );
    let same = catalog(5, T0);
    let again = signed(&keys, &loaded, &same, T0 + 70).unwrap();
    env.state.commit_catalog(&mut loaded, &again).unwrap();
    assert_eq!(
        loaded.generation(),
        1,
        "identical bytes are an idempotent no-op"
    );

    // Commit-level enforcement even when a caller verified with an empty
    // state: the store itself refuses to lower or rewrite the floor.
    let empty = signed(&keys, &first, &lower, T0 + 70).unwrap();
    let reuse = signed(&keys, &first, &rewritten, T0 + 70).unwrap();
    assert_eq!(
        env.state
            .commit_catalog(&mut loaded, &empty)
            .unwrap_err()
            .code,
        Code::Rollback
    );
    assert_eq!(
        env.state
            .commit_catalog(&mut loaded, &reuse)
            .unwrap_err()
            .code,
        Code::SequenceReuse
    );

    // Authorized rotation (v2: revoke catalog-1, enrol catalog-2).
    let (bytes, signatures) = v2(&keys, T0 + DAY);
    env.state
        .apply_rotation(&mut loaded, &bytes, &signatures, T0 + DAY)
        .unwrap();
    assert_eq!(loaded.root().version(), 2);
    assert_eq!(loaded.catalogs().accepted_sequence(CATALOG_ID), Some(5));

    // After a restart the chain replays and the floor is still 5.
    let loaded = env.state.load(&pinned(&keys)).unwrap();
    assert_eq!(loaded.root().version(), 2);
    assert_eq!(loaded.catalogs().accepted_sequence(CATALOG_ID), Some(5));
    // The new key cannot reset the sequence; the old key is revoked.
    let now = T0 + DAY + 70;
    let low = catalog(2, T0 + DAY + 10);
    let low_sig = sign("catalog-2", &keys.catalog_2, &low);
    assert_eq!(
        verify(&loaded, &low, &low_sig, now).unwrap_err(),
        Code::Rollback
    );
    let next = catalog(6, T0 + DAY + 10);
    assert_eq!(
        signed(&keys, &loaded, &next, now).unwrap_err(),
        Code::RevokedKey
    );
    let next_sig = sign("catalog-2", &keys.catalog_2, &next);
    assert!(verify(&loaded, &next, &next_sig, now).is_ok());
    library_intact(&env);
}

#[test]
fn lifecycle_untrusted_key_injection_and_unauthorized_rotation_reject() {
    let keys = keys();
    let env = env("inject");
    let mut loaded = commit_first(&keys, &env, 1, T0);
    let before = state_bytes(&env);

    // A catalog cannot vouch for its own key: a new key ID is unknown, and
    // a trusted key ID with another private key fails the signature.
    let bytes = catalog(2, T0 + 10);
    let unknown = sign("catalog-9", &keys.attacker, &bytes);
    assert_eq!(
        verify(&loaded, &bytes, &unknown, T0 + 70).unwrap_err(),
        Code::UnknownKey
    );
    let impostor = sign("catalog-1", &keys.attacker, &bytes);
    assert_eq!(
        verify(&loaded, &bytes, &impostor, T0 + 70).unwrap_err(),
        Code::SignatureInvalid
    );

    // Unauthorized rotations: one signer, attacker signers, skipped version.
    let (v2_bytes, _) = v2(&keys, T0 + DAY);
    let one = root_signatures(&v2_bytes, &[("root-a", &keys.root_a)]);
    let forged = root_signatures(
        &v2_bytes,
        &[("root-a", &keys.attacker), ("root-b", &keys.attacker)],
    );
    for signatures in [&one, &forged] {
        let error = env
            .state
            .apply_rotation(&mut loaded, &v2_bytes, signatures, T0 + DAY)
            .unwrap_err();
        assert!(
            matches!(error.code, Code::ThresholdNotMet | Code::SignatureInvalid),
            "{error}"
        );
    }
    let skip = root_bytes(&keys, 3, T0 + DAY, ("catalog-2", &keys.catalog_2), &[]);
    let skip_sigs = root_signatures(&skip, &[("root-a", &keys.root_a), ("root-b", &keys.root_b)]);
    assert_eq!(
        env.state
            .apply_rotation(&mut loaded, &skip, &skip_sigs, T0 + DAY)
            .unwrap_err()
            .code,
        Code::RootVersionNotSequential
    );
    assert_eq!(loaded.root().version(), 1);
    assert_eq!(state_bytes(&env), before, "rejections never write");
    library_intact(&env);
}

#[test]
fn lifecycle_status_and_install_gating_follow_real_timestamps() {
    let keys = keys();
    let env = env("status");
    let mut loaded = commit_first(&keys, &env, 2, T0); // 8-day lifetime
    let bytes = catalog(2, T0);
    let rooted = signed(&keys, &loaded, &bytes, T0 + 60).unwrap();

    let cases = [
        (T0 + 60, CatalogStatus::Fresh),
        (T0 + 4 * DAY, CatalogStatus::Stale),
        (T0 + 8 * DAY - 1, CatalogStatus::Stale),
        (T0 + 8 * DAY, CatalogStatus::Expired),
        (T0 - 1, CatalogStatus::NotYetPublished),
    ];
    for (now, expected) in cases {
        let status = loaded.status(&rooted, now);
        assert_eq!(status, expected, "at {now}");
        assert_eq!(status.warning().is_some(), status != CatalogStatus::Fresh);
        assert!(status.browsable());
        let install = loaded.authorize_install(&rooted, PACKAGE_ID, "1.0.0", now);
        assert_eq!(install.is_ok(), status.allows_new_install(), "at {now}");
        if let Err(error) = install {
            assert_eq!(error.code, Code::MetadataNotFresh);
        }
    }
    assert_eq!(
        loaded
            .authorize_install(&rooted, "org.asciiwall.state.nothing", "1.0.0", T0 + 60)
            .unwrap_err()
            .code,
        Code::NotInCatalog
    );

    // Rejected refreshes classify without becoming freshness states.
    let lower = catalog(1, T0);
    let error = verify_catalog_with_root(
        loaded.root(),
        loaded.catalogs(),
        &lower,
        &sign("catalog-1", &keys.catalog_1, &lower),
        T0 + 60,
    )
    .unwrap_err();
    assert_eq!(
        CatalogStatus::from_rejection(&error),
        CatalogStatus::Rollback
    );
    for status in [
        CatalogStatus::Rollback,
        CatalogStatus::Revoked,
        CatalogStatus::Unverified,
    ] {
        assert!(!status.browsable() && !status.allows_new_install());
    }

    // A later root revokes the signing key: the cached catalog turns Revoked
    // and blocks installs, yet installed artwork is untouched.
    let (v2_bytes, signatures) = v2(&keys, T0 + DAY);
    env.state
        .apply_rotation(&mut loaded, &v2_bytes, &signatures, T0 + DAY)
        .unwrap();
    assert_eq!(loaded.status(&rooted, T0 + DAY), CatalogStatus::Revoked);
    assert_eq!(
        loaded
            .authorize_install(&rooted, PACKAGE_ID, "1.0.0", T0 + DAY)
            .unwrap_err()
            .code,
        Code::RevokedKey
    );
    library_intact(&env);
}

#[test]
fn lifecycle_corrupt_oversized_and_future_state_files_are_errors() {
    let keys = keys();
    let env = env("corrupt");
    let _ = commit_first(&keys, &env, 3, T0);
    let good = state_bytes(&env);
    let path = env.state.path();
    let load = |bytes: &[u8]| {
        fs::write(&path, bytes).unwrap();
        env.state.load(&pinned(&keys)).map(|_| ()).unwrap_err().code
    };
    let edit = |change: &dyn Fn(&mut Value)| {
        let mut value: Value = serde_json::from_slice(&good).unwrap();
        change(&mut value);
        serde_json::to_vec(&value).unwrap()
    };
    assert_eq!(load(b"{not json"), Code::TrustStateCorrupt);
    assert_eq!(load(b""), Code::TrustStateCorrupt);
    assert_eq!(load(b"{\"generation\":1}"), Code::TrustStateCorrupt);
    assert_eq!(
        load(&edit(&|v| v["extra"] = json!(1))),
        Code::TrustStateCorrupt
    );
    assert_eq!(
        load(&edit(&|v| v["accepted"][0]["sha256"] = json!("zz"))),
        Code::TrustStateCorrupt
    );
    assert_eq!(
        load(&edit(&|v| v["schema_version"] = json!(2))),
        Code::TrustStateVersion
    );
    assert_eq!(
        load(&vec![b' '; MAX_TRUST_STATE_BYTES + 1]),
        Code::TrustStateCorrupt
    );
    assert_eq!(
        load(&edit(
            &|v| v["namespace"] = json!("org.asciiwall.production")
        )),
        Code::NamespaceMismatch
    );
    fs::write(&path, &good).unwrap();
    assert!(env.state.load(&pinned(&keys)).is_ok());
    assert!(path.ends_with(TRUST_STATE_FILE));
}

#[test]
fn lifecycle_forged_persisted_root_chain_does_not_replay() {
    let keys = keys();
    let env = env("chain");
    let mut loaded = commit_first(&keys, &env, 1, T0);
    let (bytes, signatures) = v2(&keys, T0 + DAY);
    env.state
        .apply_rotation(&mut loaded, &bytes, &signatures, T0 + DAY)
        .unwrap();
    let good = state_bytes(&env);

    // Replace the stored signatures with ones by an attacker.
    let forged = root_signatures(
        &bytes,
        &[("root-a", &keys.attacker), ("root-b", &keys.attacker)],
    );
    let mut value: Value = serde_json::from_slice(&good).unwrap();
    value["root_chain"][0]["signatures"] = json!(STANDARD.encode(forged));
    fs::write(env.state.path(), serde_json::to_vec(&value).unwrap()).unwrap();
    assert_eq!(
        env.state.load(&pinned(&keys)).map(|_| ()).unwrap_err().code,
        Code::TrustStateCorrupt
    );
}

#[test]
fn recovery_receipt_unlocks_expired_install_only_within_scope_and_window() {
    let keys = keys();
    let env = env("receipt");
    let mut loaded = commit_first(&keys, &env, 2, T0);
    let bytes = catalog(2, T0);
    let rooted = signed(&keys, &loaded, &bytes, T0 + 60).unwrap();
    let late = T0 + 9 * DAY;
    assert_eq!(
        loaded
            .authorize_install(&rooted, PACKAGE_ID, "1.0.0", late)
            .unwrap_err()
            .code,
        Code::MetadataNotFresh
    );

    // Invalid requests never write a receipt.
    let before = state_bytes(&env);
    let expired = RecoveryKind::ExpiredMetadataInstall;
    for bad in [
        request(RecoveryKind::StateReset, CATALOG_ID, 60),
        request(expired, "org.unknown", 60),
        request(expired, CATALOG_ID, 0),
        request(expired, CATALOG_ID, MAX_RECOVERY_WINDOW_SECONDS + 1),
        RecoveryRequest {
            reason: "short".into(),
            ..request(expired, CATALOG_ID, 60)
        },
        RecoveryRequest {
            reason: "control\u{7}character in the reason".into(),
            ..request(expired, CATALOG_ID, 60)
        },
    ] {
        assert_eq!(
            env.state
                .record_recovery(&mut loaded, &bad, late)
                .unwrap_err()
                .code,
            Code::RecoveryInvalid
        );
    }
    assert_eq!(state_bytes(&env), before);

    // A receipt for another catalog ID does not apply.
    env.state
        .record_recovery(&mut loaded, &request(expired, OTHER_ID, 3600), late)
        .unwrap();
    assert!(
        loaded
            .authorize_install(&rooted, PACKAGE_ID, "1.0.0", late)
            .is_err()
    );

    let receipt = env
        .state
        .record_recovery(&mut loaded, &request(expired, CATALOG_ID, 3600), late)
        .unwrap();
    assert_eq!((receipt.id, receipt.root_version), (2, 1));
    assert_eq!(receipt.valid_until, late + 3600);
    assert!(
        loaded
            .authorize_install(&rooted, PACKAGE_ID, "1.0.0", late)
            .is_ok()
    );
    assert_eq!(
        loaded.status(&rooted, late),
        CatalogStatus::Expired,
        "recovery never marks stale metadata current"
    );
    assert!(!loaded.status(&rooted, late).allows_new_install());
    assert_eq!(
        loaded
            .authorize_install(&rooted, PACKAGE_ID, "1.0.0", late + 3600)
            .unwrap_err()
            .code,
        Code::MetadataNotFresh,
        "window elapsed"
    );
    assert_eq!(
        loaded
            .authorize_install(&rooted, "org.asciiwall.state.nothing", "1.0.0", late)
            .unwrap_err()
            .code,
        Code::NotInCatalog,
        "the receipt does not cover an unlisted package"
    );

    // Receipts persist with reason and scope across a restart.
    let mut loaded = env.state.load(&pinned(&keys)).unwrap();
    assert_eq!(loaded.receipts().len(), 2);
    assert_eq!(loaded.receipts()[1], receipt);
    assert_eq!(loaded.receipts()[1].reason, REASON);
    assert!(
        loaded
            .authorize_install(&rooted, PACKAGE_ID, "1.0.0", late)
            .is_ok()
    );

    // Recovery does not lower the floor or re-enable a revoked key.
    let low = catalog(1, T0);
    assert_eq!(
        signed(&keys, &loaded, &low, late).unwrap_err(),
        Code::Rollback
    );
    let (v2_bytes, signatures) = v2(&keys, late);
    env.state
        .apply_rotation(&mut loaded, &v2_bytes, &signatures, late)
        .unwrap();
    env.state
        .record_recovery(
            &mut loaded,
            &request(RecoveryKind::ClockUntrusted, CATALOG_ID, 3600),
            late,
        )
        .unwrap();
    assert_eq!(
        loaded
            .authorize_install(&rooted, PACKAGE_ID, "1.0.0", late)
            .unwrap_err()
            .code,
        Code::RevokedKey
    );
    library_intact(&env);
}

#[test]
fn recovery_clock_untrusted_receipt_covers_future_dated_catalog() {
    let keys = keys();
    let env = env("clock");
    let mut loaded = env.state.load(&pinned(&keys)).unwrap();
    let bytes = catalog(1, T0 + DAY);
    let rooted = signed(&keys, &loaded, &bytes, T0 + DAY).unwrap();
    let behind = T0 + 60; // device clock is a day behind
    assert_eq!(
        loaded.status(&rooted, behind),
        CatalogStatus::NotYetPublished
    );
    assert!(
        loaded
            .authorize_install(&rooted, PACKAGE_ID, "1.0.0", behind)
            .is_err()
    );
    let expired = RecoveryKind::ExpiredMetadataInstall;
    env.state
        .record_recovery(&mut loaded, &request(expired, CATALOG_ID, 3600), behind)
        .unwrap();
    assert!(
        loaded
            .authorize_install(&rooted, PACKAGE_ID, "1.0.0", behind)
            .is_err(),
        "an expiry receipt does not cover a clock problem"
    );
    let clock = RecoveryKind::ClockUntrusted;
    env.state
        .record_recovery(&mut loaded, &request(clock, CATALOG_ID, 3600), behind)
        .unwrap();
    assert!(
        loaded
            .authorize_install(&rooted, PACKAGE_ID, "1.0.0", behind)
            .is_ok()
    );
    assert_eq!(
        loaded.status(&rooted, behind),
        CatalogStatus::NotYetPublished
    );
}

#[test]
fn recovery_interrupted_and_failed_writes_leave_coherent_state() {
    let keys = keys();
    let env = env("interrupt");
    let mut loaded = commit_first(&keys, &env, 1, T0);
    let before = state_bytes(&env);
    let state_dir = env.dir.join("state");
    let temp = state_dir.join("catalog-trust-state.json.tmp");

    // A crash after writing the temporary file but before the rename.
    fs::write(&temp, b"{\"schema_ver").unwrap();
    let reloaded = env.state.load(&pinned(&keys)).unwrap();
    assert_eq!(reloaded.catalogs().accepted_sequence(CATALOG_ID), Some(1));
    assert_eq!(state_bytes(&env), before);
    // The next commit replaces the leftover and succeeds.
    let next = catalog(2, T0 + 120);
    let rooted = signed(&keys, &loaded, &next, T0 + 180).unwrap();
    env.state.commit_catalog(&mut loaded, &rooted).unwrap();
    assert_eq!(loaded.generation(), 2);
    assert!(!temp.exists());

    // An I/O failure during commit: memory and disk both stay on the old
    // generation, and the floor does not move.
    let good = state_bytes(&env);
    fs::create_dir(&temp).unwrap();
    let third = catalog(3, T0 + 240);
    let rooted = signed(&keys, &loaded, &third, T0 + 300).unwrap();
    assert_eq!(
        env.state
            .commit_catalog(&mut loaded, &rooted)
            .unwrap_err()
            .code,
        Code::TrustStateIo
    );
    assert_eq!(loaded.generation(), 2);
    assert_eq!(loaded.catalogs().accepted_sequence(CATALOG_ID), Some(2));
    assert_eq!(state_bytes(&env), good);

    // Same for an interrupted rotation: root stays v1, chain untouched.
    let (v2_bytes, signatures) = v2(&keys, T0 + DAY);
    assert!(
        env.state
            .apply_rotation(&mut loaded, &v2_bytes, &signatures, T0 + DAY)
            .is_err()
    );
    assert_eq!(loaded.root().version(), 1);
    assert_eq!(state_bytes(&env), good);
    library_intact(&env);
}

#[test]
fn recovery_stale_snapshot_and_deleted_file_cannot_lower_the_floor() {
    let keys = keys();
    let env = env("stale");
    let mut a = commit_first(&keys, &env, 1, T0);
    let mut b = env.state.load(&pinned(&keys)).unwrap();
    let five = catalog(5, T0 + 100);
    let rooted = signed(&keys, &a, &five, T0 + 160).unwrap();
    env.state.commit_catalog(&mut a, &rooted).unwrap();

    // `b` still believes the floor is 1 and tries to write sequence 2.
    let two = catalog(2, T0 + 200);
    let rooted_b = signed(&keys, &b, &two, T0 + 260).unwrap();
    assert_eq!(
        env.state
            .commit_catalog(&mut b, &rooted_b)
            .unwrap_err()
            .code,
        Code::TrustStateConflict
    );
    let current = env.state.load(&pinned(&keys)).unwrap();
    assert_eq!(current.catalogs().accepted_sequence(CATALOG_ID), Some(5));

    // Deleting the file under a live snapshot is detected, not rewritten.
    fs::remove_file(env.state.path()).unwrap();
    let six = catalog(6, T0 + 300);
    let rooted = signed(&keys, &a, &six, T0 + 360).unwrap();
    assert_eq!(
        env.state.commit_catalog(&mut a, &rooted).unwrap_err().code,
        Code::TrustStateConflict
    );
    assert!(!env.state.path().exists());
}

#[test]
fn recovery_corrupt_state_reset_is_explicit_receipted_and_quarantined() {
    let keys = keys();
    let env = env("reset");
    let _ = commit_first(&keys, &env, 9, T0);

    // Healthy state: nothing to reset.
    assert_eq!(
        env.state
            .reset_corrupt(&pinned(&keys), REASON, T0 + 5)
            .unwrap_err()
            .code,
        Code::RecoveryInvalid
    );

    fs::write(env.state.path(), b"\0\0 torn").unwrap();
    assert_eq!(
        env.state.load(&pinned(&keys)).map(|_| ()).unwrap_err().code,
        Code::TrustStateCorrupt
    );
    assert_eq!(
        env.state
            .reset_corrupt(&pinned(&keys), "no", T0 + 5)
            .unwrap_err()
            .code,
        Code::RecoveryInvalid
    );
    assert!(
        env.state.load(&pinned(&keys)).is_err(),
        "still corrupt, never auto-reset"
    );

    let fresh = env
        .state
        .reset_corrupt(&pinned(&keys), REASON, T0 + 5)
        .unwrap();
    assert_eq!(fresh.catalogs().accepted_sequence(CATALOG_ID), None);
    assert_eq!(fresh.receipts().len(), 1);
    assert_eq!(fresh.receipts()[0].kind, RecoveryKind::StateReset);
    assert_eq!(fresh.receipts()[0].reason, REASON);
    assert!(fresh.receipts()[0].catalog_id.is_none());
    assert_eq!(
        fs::read(
            env.dir
                .join("state")
                .join("catalog-trust-state.json.corrupt")
        )
        .unwrap(),
        b"\0\0 torn",
        "the damaged file is kept as evidence"
    );
    assert_eq!(env.state.load(&pinned(&keys)).unwrap().receipts().len(), 1);

    // A future-schema file is never overwritten by a reset.
    let mut value: Value = serde_json::from_slice(&state_bytes(&env)).unwrap();
    value["schema_version"] = json!(99);
    fs::write(env.state.path(), serde_json::to_vec(&value).unwrap()).unwrap();
    assert_eq!(
        env.state
            .reset_corrupt(&pinned(&keys), REASON, T0 + 9)
            .unwrap_err()
            .code,
        Code::TrustStateVersion
    );
    library_intact(&env);
}
