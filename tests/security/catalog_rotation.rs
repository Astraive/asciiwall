//! SEC-008 catalog key-trust review and compromise-recovery rehearsal.
//!
//! Every key is a throwaway Ed25519 key from a fixed test seed in the
//! `org.asciiwall.nonproduction.rehearsal` trust namespace. No production key,
//! network access or secret is used: "the network" is byte buffers handed to
//! the verifier, and a denied network means those bytes never arrive. Installed
//! wallpapers are a local library that changes only after a catalog and the
//! downloaded artifact pass every check.

use std::collections::BTreeMap;

use ascii_library::{
    CATALOG_DOMAIN_SEPARATOR, CatalogTrustState, Envelope, ErrorCode as Code, KeyRole,
    PRODUCTION_NAMESPACE, RootedCatalog, TRUST_ROOT_DOMAIN_SEPARATOR, TrustRoot,
    verify_catalog_with_root,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const NAMESPACE: &str = "org.asciiwall.nonproduction.rehearsal";
const CATALOG_ID: &str = "org.asciiwall.rehearsal";
const RECOVERY_CATALOG_ID: &str = "org.asciiwall.rehearsal.r2";
const ORIGIN: &str = "https://downloads.rehearsal.test";
const MIRROR: &str = "https://mirror.rehearsal.test";
const DAY: i64 = 86_400;
/// 2026-11-11T00:00:00Z
const T0: i64 = 1_794_355_200;

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

/// Strict `YYYY-MM-DDTHH:MM:SSZ` for Unix seconds (civil-from-days).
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
            let envelope = envelope(id, key, TRUST_ROOT_DOMAIN_SEPARATOR, bytes);
            json!({ "scheme": envelope.scheme, "key_id": envelope.key_id, "signature": envelope.signature })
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

#[derive(Clone)]
struct RootSpec<'a> {
    namespace: &'a str,
    version: u64,
    issued_at: i64,
    catalog_ids: Vec<&'a str>,
    root_keys: Vec<(&'a str, &'a SigningKey)>,
    root_threshold: usize,
    catalog_keys: Vec<(&'a str, &'a SigningKey)>,
    revoked: Vec<&'a str>,
    origins: Vec<&'a str>,
}

impl RootSpec<'_> {
    fn bytes(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(&json!({
            "trust_root_version": "1.0",
            "namespace": self.namespace,
            "version": self.version,
            "issued_at": utc(self.issued_at),
            "expires_at": utc(self.issued_at + 365 * DAY),
            "catalog_ids": self.catalog_ids,
            "root_keys": self.root_keys.iter().map(|(id, key)| key_json(id, key)).collect::<Vec<_>>(),
            "root_threshold": self.root_threshold,
            "catalog_keys": self.catalog_keys.iter().map(|(id, key)| key_json(id, key)).collect::<Vec<_>>(),
            "revoked_key_ids": self.revoked,
            "allowed_origins": self.origins,
        }))
        .unwrap()
    }
}

struct Keys {
    root_a: SigningKey,
    root_b: SigningKey,
    root_c: SigningKey,
    root_d: SigningKey,
    catalog_1: SigningKey,
    catalog_2: SigningKey,
    attacker: SigningKey,
}

fn keys() -> Keys {
    Keys {
        root_a: key(0xa1),
        root_b: key(0xb2),
        root_c: key(0xc3),
        root_d: key(0xd4),
        catalog_1: key(0x11),
        catalog_2: key(0x22),
        attacker: key(0xee),
    }
}

fn root_v1(keys: &Keys) -> RootSpec<'_> {
    RootSpec {
        namespace: NAMESPACE,
        version: 1,
        issued_at: T0,
        catalog_ids: vec![CATALOG_ID],
        root_keys: vec![
            ("root-a", &keys.root_a),
            ("root-b", &keys.root_b),
            ("root-c", &keys.root_c),
        ],
        root_threshold: 2,
        catalog_keys: vec![("catalog-1", &keys.catalog_1)],
        revoked: vec![],
        origins: vec![ORIGIN, MIRROR],
    }
}

fn pinned_root(keys: &Keys) -> TrustRoot {
    let bytes = root_v1(keys).bytes();
    let signatures = root_signatures(
        &bytes,
        &[("root-a", &keys.root_a), ("root-b", &keys.root_b)],
    );
    TrustRoot::load_pinned(&bytes, &signatures, NAMESPACE, T0 + 1).unwrap()
}

fn artifact(name: &str) -> Vec<u8> {
    format!("synthetic declarative package bytes for {name}").into_bytes()
}

fn entry(name: &str, url: &str) -> Value {
    let bytes = artifact(name);
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    json!({
        "id": format!("org.asciiwall.rehearsal.{name}"),
        "version": "1.0.0",
        "name": format!("Rehearsal {name}"),
        "summary": "Synthetic SEC-008 rehearsal entry.",
        "source_kind": "scene",
        "license": "CC0-1.0",
        "authors": ["SEC-008 rehearsal"],
        "tags": ["rehearsal"],
        "engine_min_version": "0.1.0",
        "features_required": ["scene-v1"],
        "capabilities_required": [],
        "capabilities_optional": [],
        "package": { "url": url, "sha256": hash, "size": bytes.len() },
    })
}

fn package_url(origin: &str, name: &str) -> String {
    format!("{origin}/packages/{name}.asciiwall")
}

fn catalog_value(id: &str, sequence: u64, published: i64, entries: Vec<Value>) -> Value {
    json!({
        "catalog_version": "1.0",
        "catalog_id": id,
        "sequence": sequence,
        "published_at": utc(published),
        "expires_at": utc(published + 7 * DAY),
        "entries": entries,
    })
}

fn standard_entries() -> Vec<Value> {
    vec![
        entry("aurora", &package_url(ORIGIN, "aurora")),
        entry("rain", &package_url(MIRROR, "rain")),
    ]
}

fn catalog(id: &str, sequence: u64, published: i64) -> Vec<u8> {
    serde_json::to_vec(&catalog_value(id, sequence, published, standard_entries())).unwrap()
}

fn sign_catalog(key_id: &str, key: &SigningKey, bytes: &[u8]) -> Envelope {
    envelope(key_id, key, CATALOG_DOMAIN_SEPARATOR, bytes)
}

/// Installed local wallpapers: package id -> archive bytes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Library(BTreeMap<String, Vec<u8>>);

impl Library {
    fn usable(&self) -> bool {
        self.0.values().all(|bytes| !bytes.is_empty())
    }
}

/// Client refresh: verify, then (only then) commit. A failure, including a
/// denied network (`None`), leaves state and installed wallpapers untouched.
fn refresh(
    root: &TrustRoot,
    state: &mut CatalogTrustState,
    library: &Library,
    fetched: Option<(&[u8], &Envelope)>,
    now: i64,
) -> Result<RootedCatalog, Code> {
    let before_state = state.clone();
    let before_library = library.clone();
    let result = match fetched {
        // A denied network or hosting outage delivers no signature document.
        None => Envelope::parse(b"")
            .map(|_| unreachable!())
            .map_err(|error| error.code),
        Some((bytes, envelope)) => {
            verify_catalog_with_root(root, state, bytes, envelope, now).map_err(|error| error.code)
        }
    };
    match &result {
        Ok(catalog) => state.commit(catalog),
        Err(_) => assert_eq!(*state, before_state, "failed refresh changed trust state"),
    }
    assert_eq!(
        *library, before_library,
        "refresh changed installed packages"
    );
    assert!(library.usable(), "installed wallpapers stopped working");
    result
}

fn install(
    catalog: &RootedCatalog,
    library: &mut Library,
    name: &str,
    bytes: &[u8],
    now: i64,
) -> Result<(), Code> {
    let id = format!("org.asciiwall.rehearsal.{name}");
    let entry = catalog
        .authorize_install(&id, "1.0.0", now)
        .map_err(|error| error.code)?;
    entry
        .package
        .verify_bytes(bytes)
        .map_err(|error| error.code)?;
    library.0.insert(id, bytes.to_vec());
    Ok(())
}

#[test]
fn pinned_root_requires_threshold_role_namespace_and_validity() {
    let keys = keys();
    let bytes = root_v1(&keys).bytes();
    let root = pinned_root(&keys);
    assert!(root.is_nonproduction());
    assert_eq!(root.version(), 1);
    assert_eq!(root.key_role("root-a"), Some(KeyRole::Root));
    assert_eq!(root.key_role("catalog-1"), Some(KeyRole::Catalog));

    let load = |signers: &[(&str, &SigningKey)], namespace: &str, now: i64| {
        TrustRoot::load_pinned(&bytes, &root_signatures(&bytes, signers), namespace, now)
            .map(|_| ())
            .map_err(|error| error.code)
    };
    assert_eq!(
        load(&[("root-a", &keys.root_a)], NAMESPACE, T0),
        Err(Code::ThresholdNotMet)
    );
    assert_eq!(
        load(
            &[("root-a", &keys.root_a), ("root-a", &keys.root_a)],
            NAMESPACE,
            T0
        ),
        Err(Code::ThresholdNotMet),
        "one key signing twice counts once"
    );
    assert_eq!(
        load(&[("catalog-1", &keys.catalog_1)], NAMESPACE, T0),
        Err(Code::WrongKeyRole),
        "online catalog keys never approve trust roots"
    );
    assert_eq!(
        load(
            &[("root-a", &keys.root_a), ("root-z", &keys.attacker)],
            NAMESPACE,
            T0
        ),
        Err(Code::ThresholdNotMet)
    );
    assert_eq!(
        load(
            &[("root-a", &keys.root_b), ("root-b", &keys.root_b)],
            NAMESPACE,
            T0
        ),
        Err(Code::ThresholdNotMet),
        "a signature under the wrong key id does not verify"
    );
    let both = [("root-a", &keys.root_a), ("root-b", &keys.root_b)];
    assert_eq!(
        load(&both, PRODUCTION_NAMESPACE, T0),
        Err(Code::NamespaceMismatch),
        "a rehearsal root is never accepted as the production root"
    );
    assert_eq!(
        load(&both, NAMESPACE, T0 + 366 * DAY),
        Err(Code::RootExpired)
    );
    assert_eq!(load(&both, NAMESPACE, T0 - DAY), Err(Code::TimestampOrder));
    assert_eq!(load(&both, NAMESPACE, T0), Ok(()));
}

#[test]
fn malformed_weak_and_conflicting_root_keys_are_rejected() {
    let keys = keys();
    let base = root_v1(&keys);
    let check = |bytes: Vec<u8>| {
        let signatures = root_signatures(
            &bytes,
            &[("root-a", &keys.root_a), ("root-b", &keys.root_b)],
        );
        TrustRoot::load_pinned(&bytes, &signatures, NAMESPACE, T0)
            .map(|_| ())
            .map_err(|error| error.code)
    };
    let edit = |change: &dyn Fn(&mut Value)| {
        let mut value: Value = serde_json::from_slice(&base.bytes()).unwrap();
        change(&mut value);
        serde_json::to_vec(&value).unwrap()
    };

    assert_eq!(
        check(edit(&|v| v["catalog_keys"][0]["scheme"] = json!("rsa-1024"))),
        Err(Code::UnsupportedScheme)
    );
    // The identity point has small order and would accept forged signatures
    // under non-strict verification.
    let mut identity = [0_u8; 32];
    identity[0] = 1;
    assert_eq!(
        check(edit(
            &|v| v["catalog_keys"][0]["public_key"] = json!(STANDARD.encode(identity))
        )),
        Err(Code::InvalidTrustKey)
    );
    assert_eq!(
        check(edit(&|v| v["catalog_keys"][0]["public_key"] = json!("AAAA"))),
        Err(Code::InvalidTrustKey)
    );
    assert_eq!(
        check(edit(
            &|v| v["catalog_keys"][0]["key_id"] = json!("Catalog 1")
        )),
        Err(Code::InvalidKeyId)
    );
    assert_eq!(
        check(edit(&|v| v["catalog_keys"][0]["key_id"] = json!("root-a"))),
        Err(Code::TrustRootInvalid),
        "one key id cannot hold two roles"
    );
    assert_eq!(
        check(edit(&|v| {
            v["catalog_keys"][0]["public_key"] = v["root_keys"][0]["public_key"].clone();
        })),
        Err(Code::TrustRootInvalid),
        "one public key cannot hold two roles under different ids"
    );
    assert_eq!(
        check(edit(&|v| v["revoked_key_ids"] = json!(["catalog-1"]))),
        Err(Code::TrustRootInvalid)
    );
    assert_eq!(
        check(edit(&|v| v["root_threshold"] = json!(0))),
        Err(Code::TrustRootInvalid)
    );
    assert_eq!(
        check(edit(&|v| v["root_threshold"] = json!(4))),
        Err(Code::TrustRootInvalid)
    );
    assert_eq!(
        check(edit(
            &|v| v["allowed_origins"] = json!(["https://downloads.rehearsal.test/path"])
        )),
        Err(Code::InvalidUrl)
    );
    assert_eq!(
        check(edit(
            &|v| v["allowed_origins"] = json!(["http://downloads.rehearsal.test"])
        )),
        Err(Code::InvalidUrl)
    );
    assert_eq!(
        check(edit(
            &|v| v["updater_url"] = json!("https://downloads.rehearsal.test/setup.exe")
        )),
        Err(Code::TrustRootMalformed),
        "trust roots cannot carry updater locations"
    );
    assert_eq!(
        check(edit(&|v| v["expires_at"] = json!(utc(T0 + 500 * DAY)))),
        Err(Code::LifetimeTooLong)
    );
    assert_eq!(
        check(edit(&|v| v["namespace"] = json!("org.asciiwall.staging"))),
        Err(Code::InvalidNamespace)
    );
}

#[test]
fn catalog_signatures_cover_exact_bytes_domain_and_role() {
    let keys = keys();
    let root = pinned_root(&keys);
    let state = CatalogTrustState::new();
    let bytes = catalog(CATALOG_ID, 1, T0);
    let verify = |bytes: &[u8], envelope: &Envelope| {
        verify_catalog_with_root(&root, &state, bytes, envelope, T0)
            .map(|_| ())
            .map_err(|error| error.code)
    };
    let good = sign_catalog("catalog-1", &keys.catalog_1, &bytes);
    assert_eq!(verify(&bytes, &good), Ok(()));

    let reformatted =
        serde_json::to_vec_pretty(&serde_json::from_slice::<Value>(&bytes).unwrap()).unwrap();
    assert_eq!(verify(&reformatted, &good), Err(Code::SignatureInvalid));
    let mut extended = bytes.clone();
    extended.push(b' ');
    assert_eq!(verify(&extended, &good), Err(Code::SignatureInvalid));

    // The same key over the same bytes in another domain (raw, trust root, or
    // an application-update manifest) never verifies as a catalog.
    for domain in [
        b"".as_slice(),
        TRUST_ROOT_DOMAIN_SEPARATOR,
        b"asciiwall-app-update-v1\0",
    ] {
        assert_eq!(
            verify(
                &bytes,
                &envelope("catalog-1", &keys.catalog_1, domain, &bytes)
            ),
            Err(Code::SignatureInvalid)
        );
    }
    assert_eq!(
        verify(&bytes, &sign_catalog("unknown", &keys.attacker, &bytes)),
        Err(Code::UnknownKey)
    );
    assert_eq!(
        verify(&bytes, &sign_catalog("root-a", &keys.root_a, &bytes)),
        Err(Code::WrongKeyRole),
        "offline root keys do not sign catalogs"
    );
    let mut rsa = good.clone();
    rsa.scheme = "rsa-sha1".into();
    assert_eq!(verify(&bytes, &rsa), Err(Code::UnsupportedScheme));
}

#[test]
fn rollback_reuse_lifetime_and_stale_metadata_fail_without_mutation() {
    let keys = keys();
    let root = pinned_root(&keys);
    let mut state = CatalogTrustState::new();
    let mut library = Library::default();
    let sign = |bytes: &[u8]| sign_catalog("catalog-1", &keys.catalog_1, bytes);

    let first = catalog(CATALOG_ID, 5, T0);
    let first_sig = sign(&first);
    let accepted = refresh(&root, &mut state, &library, Some((&first, &first_sig)), T0).unwrap();
    install(&accepted, &mut library, "aurora", &artifact("aurora"), T0).unwrap();
    assert_eq!(state.accepted_sequence(CATALOG_ID), Some(5));

    // Re-reading the identical accepted bytes is idempotent.
    assert!(
        refresh(
            &root,
            &mut state,
            &library,
            Some((&first, &first_sig)),
            T0 + 60
        )
        .is_ok()
    );

    let older = catalog(CATALOG_ID, 4, T0 + 60);
    assert_eq!(
        refresh(
            &root,
            &mut state,
            &library,
            Some((&older, &sign(&older))),
            T0 + 60
        )
        .unwrap_err(),
        Code::Rollback
    );
    let reused = catalog(CATALOG_ID, 5, T0 + 60);
    assert_eq!(
        refresh(
            &root,
            &mut state,
            &library,
            Some((&reused, &sign(&reused))),
            T0 + 60
        )
        .unwrap_err(),
        Code::SequenceReuse,
        "a sequence names exactly one byte string"
    );
    let foreign_id = catalog("org.asciiwall.other", 9, T0 + 60);
    assert_eq!(
        refresh(
            &root,
            &mut state,
            &library,
            Some((&foreign_id, &sign(&foreign_id))),
            T0 + 60
        )
        .unwrap_err(),
        Code::UnauthorizedCatalog
    );
    let long_lived = {
        let mut value = catalog_value(CATALOG_ID, 6, T0, standard_entries());
        value["expires_at"] = json!(utc(T0 + 90 * DAY));
        serde_json::to_vec(&value).unwrap()
    };
    assert_eq!(
        refresh(
            &root,
            &mut state,
            &library,
            Some((&long_lived, &sign(&long_lived))),
            T0 + 60
        )
        .unwrap_err(),
        Code::LifetimeTooLong,
        "bounded expiry limits freeze attacks"
    );

    // Stale offline metadata: still verifiable and browsable, never installable.
    let after_expiry = T0 + 8 * DAY;
    assert_eq!(
        install(
            &accepted,
            &mut library,
            "rain",
            &artifact("rain"),
            after_expiry
        ),
        Err(Code::MetadataNotFresh)
    );
    assert_eq!(
        refresh(&root, &mut state, &library, None, after_expiry).unwrap_err(),
        Code::EnvelopeMalformed,
        "an outage is an error, never an unsigned fallback"
    );
    assert_eq!(library.0.len(), 1);
    assert!(library.usable());
}

#[test]
fn origins_hashes_and_executables_are_enforced() {
    let keys = keys();
    let root = pinned_root(&keys);
    let state = CatalogTrustState::new();
    let check = |entries: Vec<Value>| {
        let bytes = serde_json::to_vec(&catalog_value(CATALOG_ID, 1, T0, entries)).unwrap();
        let envelope = sign_catalog("catalog-1", &keys.catalog_1, &bytes);
        verify_catalog_with_root(&root, &state, &bytes, &envelope, T0).map_err(|error| error.code)
    };

    assert_eq!(
        check(vec![entry(
            "aurora",
            "https://evil.example.test/aurora.asciiwall"
        )])
        .unwrap_err(),
        Code::UnauthorizedOrigin
    );
    assert_eq!(
        check(vec![entry(
            "aurora",
            "https://downloads.rehearsal.test:8443/aurora.asciiwall"
        )])
        .unwrap_err(),
        Code::UnauthorizedOrigin,
        "a different port is a different origin"
    );
    let mut with_preview = entry("aurora", &package_url(ORIGIN, "aurora"));
    with_preview["preview"] = json!({ "url": "https://tracker.example.test/p.png", "sha256": "0".repeat(63) + "1", "size": 10 });
    assert_eq!(
        check(vec![with_preview]).unwrap_err(),
        Code::UnauthorizedOrigin
    );
    for path in [
        "/AsciiWall-Setup.exe",
        "/AsciiWall.MSI",
        "/update.ps1",
        "/aurora.asciiwall.dll",
        "/AsciiWall.msixbundle?channel=stable",
    ] {
        assert_eq!(
            check(vec![entry("aurora", &format!("{ORIGIN}{path}"))]).unwrap_err(),
            Code::ExecutableUrl,
            "{path}"
        );
    }

    let verified = check(standard_entries()).unwrap();
    let entry = verified
        .authorize_install("org.asciiwall.rehearsal.aurora", "1.0.0", T0)
        .unwrap();
    assert!(entry.package.verify_bytes(&artifact("aurora")).is_ok());
    let mut tampered = artifact("aurora");
    tampered[0] ^= 1;
    assert_eq!(
        entry.package.verify_bytes(&tampered).unwrap_err().code,
        Code::HashMismatch
    );
    assert_eq!(
        entry
            .package
            .verify_bytes(&artifact("aurora!"))
            .unwrap_err()
            .code,
        Code::SizeMismatch
    );
    assert_eq!(
        verified
            .authorize_install("org.asciiwall.rehearsal.unlisted", "1.0.0", T0)
            .unwrap_err()
            .code,
        Code::NotInCatalog
    );
}

/// The SEC-008 test-plan procedure with throwaway keys: old, expired and
/// unknown-key metadata; a simulated catalog-key compromise; root rotation with
/// revocation; denied network; and recovery. Installed wallpapers keep working
/// through every failure.
#[test]
fn compromise_rotation_and_recovery_rehearsal() {
    let keys = keys();
    let mut root = pinned_root(&keys);
    let mut state = CatalogTrustState::new();
    let mut library = Library::default();

    let first = catalog(CATALOG_ID, 1, T0);
    let first_sig = sign_catalog("catalog-1", &keys.catalog_1, &first);
    let accepted = refresh(&root, &mut state, &library, Some((&first, &first_sig)), T0).unwrap();
    install(&accepted, &mut library, "aurora", &artifact("aurora"), T0).unwrap();

    // 1. Denied network and unknown-key metadata fail closed.
    assert!(refresh(&root, &mut state, &library, None, T0 + 10).is_err());
    let forged = catalog(CATALOG_ID, 2, T0 + 10);
    let forged_sig = sign_catalog("catalog-1", &keys.attacker, &forged);
    assert_eq!(
        refresh(
            &root,
            &mut state,
            &library,
            Some((&forged, &forged_sig)),
            T0 + 10
        )
        .unwrap_err(),
        Code::SignatureInvalid,
        "claiming a trusted key id does not help without its private key"
    );

    // 2. catalog-1 is stolen. A malicious catalog at the maximum sequence is
    //    validly signed, so clients accept it, and it freezes honest updates.
    let t_compromise = T0 + DAY;
    let malicious = serde_json::to_vec(&catalog_value(
        CATALOG_ID,
        u64::MAX,
        t_compromise,
        vec![
            entry("aurora", &package_url(ORIGIN, "aurora")),
            entry("trojan", &package_url(MIRROR, "trojan")),
        ],
    ))
    .unwrap();
    let malicious_sig = sign_catalog("catalog-1", &keys.catalog_1, &malicious);
    refresh(
        &root,
        &mut state,
        &library,
        Some((&malicious, &malicious_sig)),
        t_compromise,
    )
    .unwrap();
    let honest = catalog(CATALOG_ID, 2, t_compromise + 60);
    let honest_sig = sign_catalog("catalog-1", &keys.catalog_1, &honest);
    assert_eq!(
        refresh(
            &root,
            &mut state,
            &library,
            Some((&honest, &honest_sig)),
            t_compromise + 60
        )
        .unwrap_err(),
        Code::Rollback,
        "without recovery the honest publisher is frozen out"
    );

    // 3. Offline root holders draft root v2: revoke catalog-1 and root-c,
    //    enrol catalog-2 and root-d, and move to a fresh catalog id.
    let t_rotate = t_compromise + 2 * 3600;
    let v2 = RootSpec {
        version: 2,
        issued_at: t_rotate,
        catalog_ids: vec![RECOVERY_CATALOG_ID],
        root_keys: vec![
            ("root-a", &keys.root_a),
            ("root-b", &keys.root_b),
            ("root-d", &keys.root_d),
        ],
        catalog_keys: vec![("catalog-2", &keys.catalog_2)],
        revoked: vec!["catalog-1", "root-c"],
        ..root_v1(&keys)
    };
    let v2_bytes = v2.bytes();
    let rotate = |root: &TrustRoot, bytes: &[u8], signers: &[(&str, &SigningKey)]| {
        root.verify_rotation(bytes, &root_signatures(bytes, signers), t_rotate)
            .map_err(|error| error.code)
    };
    assert_eq!(
        rotate(
            &root,
            &v2_bytes,
            &[("root-d", &keys.root_d), ("root-a", &keys.root_a)]
        )
        .unwrap_err(),
        Code::ThresholdNotMet,
        "one old root key plus a new key cannot meet the old threshold"
    );
    assert_eq!(
        rotate(
            &root,
            &v2_bytes,
            &[("catalog-1", &keys.catalog_1), ("root-a", &keys.root_a)]
        )
        .unwrap_err(),
        Code::ThresholdNotMet,
        "a stolen catalog key cannot stand in for a root key"
    );
    assert_eq!(
        rotate(
            &root,
            &v2_bytes,
            &[
                ("root-a", &keys.root_a),
                ("root-c", &keys.root_c),
                ("root-d", &keys.root_d)
            ]
        )
        .unwrap_err(),
        Code::ThresholdNotMet,
        "a root key the successor revokes does not count"
    );
    assert_eq!(
        rotate(
            &root,
            &v2_bytes,
            &[("root-a", &keys.root_a), ("root-b", &keys.root_b)]
        )
        .map(|_| ()),
        Ok(()),
        "a and b are in both key sets, so they meet both thresholds"
    );
    let skipped = RootSpec {
        version: 3,
        ..v2.clone()
    }
    .bytes();
    let all = [
        ("root-a", &keys.root_a),
        ("root-b", &keys.root_b),
        ("root-d", &keys.root_d),
    ];
    assert_eq!(
        rotate(&root, &skipped, &all).unwrap_err(),
        Code::RootVersionNotSequential
    );
    let moved = RootSpec {
        namespace: PRODUCTION_NAMESPACE,
        ..v2.clone()
    }
    .bytes();
    assert_eq!(
        rotate(&root, &moved, &all).unwrap_err(),
        Code::NamespaceMismatch
    );

    // 4. Denied network while the rotation is pending changes nothing.
    assert!(refresh(&root, &mut state, &library, None, t_rotate).is_err());
    assert_eq!(library.0.len(), 1);

    // 5. Apply the approved rotation.
    root = rotate(&root, &v2_bytes, &all).unwrap();
    assert_eq!(root.version(), 2);
    assert!(root.is_revoked("catalog-1") && root.is_revoked("root-c"));
    assert_eq!(root.key_role("catalog-1"), None);

    let stolen = catalog(RECOVERY_CATALOG_ID, 1, t_rotate + 60);
    let stolen_sig = sign_catalog("catalog-1", &keys.catalog_1, &stolen);
    assert_eq!(
        refresh(
            &root,
            &mut state,
            &library,
            Some((&stolen, &stolen_sig)),
            t_rotate + 60
        )
        .unwrap_err(),
        Code::RevokedKey
    );
    let old_id = catalog(CATALOG_ID, 3, t_rotate + 60);
    let old_id_sig = sign_catalog("catalog-2", &keys.catalog_2, &old_id);
    assert_eq!(
        refresh(
            &root,
            &mut state,
            &library,
            Some((&old_id, &old_id_sig)),
            t_rotate + 60
        )
        .unwrap_err(),
        Code::Rollback,
        "the frozen catalog id stays frozen"
    );
    let retired = catalog(CATALOG_ID, 1, t_rotate + 60);
    let retired_sig = sign_catalog("catalog-2", &keys.catalog_2, &retired);
    let fresh_state = CatalogTrustState::new();
    assert_eq!(
        verify_catalog_with_root(&root, &fresh_state, &retired, &retired_sig, t_rotate + 60)
            .unwrap_err()
            .code,
        Code::UnauthorizedCatalog,
        "the retired catalog id is not trusted by root v2"
    );

    // 6. Recovery: an honest catalog under the new id, signed by catalog-2.
    let recovered = catalog(RECOVERY_CATALOG_ID, 1, t_rotate + 120);
    let recovered_sig = sign_catalog("catalog-2", &keys.catalog_2, &recovered);
    let verified = refresh(
        &root,
        &mut state,
        &library,
        Some((&recovered, &recovered_sig)),
        t_rotate + 120,
    )
    .unwrap();
    assert_eq!(verified.root_version(), 2);
    assert_eq!(state.accepted_sequence(RECOVERY_CATALOG_ID), Some(1));
    assert_eq!(
        verified
            .authorize_install("org.asciiwall.rehearsal.trojan", "1.0.0", t_rotate + 120)
            .unwrap_err()
            .code,
        Code::NotInCatalog
    );
    install(
        &verified,
        &mut library,
        "rain",
        &artifact("rain"),
        t_rotate + 120,
    )
    .unwrap();
    assert_eq!(library.0.len(), 2);
    assert!(library.usable());

    // A client still on root v1 cannot use the new key or id until it receives
    // the rotation through a trusted path, and still accepts the stolen key
    // until that catalog expires: offline clients get no immediate revocation.
    let offline = pinned_root(&keys);
    assert_eq!(
        verify_catalog_with_root(
            &offline,
            &fresh_state,
            &recovered,
            &recovered_sig,
            t_rotate + 120
        )
        .unwrap_err()
        .code,
        Code::UnknownKey
    );
    let stale = verify_catalog_with_root(
        &offline,
        &fresh_state,
        &malicious,
        &malicious_sig,
        t_compromise + 8 * DAY,
    )
    .unwrap();
    assert!(
        !stale
            .trusted()
            .allows_remote_install(t_compromise + 8 * DAY),
        "after expiry the stolen-key catalog authorizes no installs"
    );
}

#[test]
fn expired_roots_rotate_forward_but_expired_successors_do_not() {
    let keys = keys();
    let root = pinned_root(&keys);
    let signers = [("root-a", &keys.root_a), ("root-b", &keys.root_b)];
    let late = T0 + 400 * DAY;

    let expired_next = RootSpec {
        version: 2,
        ..root_v1(&keys)
    }
    .bytes();
    assert_eq!(
        root.verify_rotation(
            &expired_next,
            &root_signatures(&expired_next, &signers),
            late
        )
        .unwrap_err()
        .code,
        Code::RootExpired
    );
    let fresh_next = RootSpec {
        version: 2,
        issued_at: late,
        ..root_v1(&keys)
    }
    .bytes();
    let next = root
        .verify_rotation(&fresh_next, &root_signatures(&fresh_next, &signers), late)
        .unwrap();
    assert_eq!(next.version(), 2);

    let catalog_bytes = catalog(CATALOG_ID, 1, T0);
    let envelope = sign_catalog("catalog-1", &keys.catalog_1, &catalog_bytes);
    assert_eq!(
        verify_catalog_with_root(
            &root,
            &CatalogTrustState::new(),
            &catalog_bytes,
            &envelope,
            late
        )
        .unwrap_err()
        .code,
        Code::RootExpired,
        "an expired root verifies no catalogs"
    );
}
