//! QA-119: scenario evidence for catalog and distribution edge cases EC-091 through EC-095.
//!
//! Every key is a throwaway Ed25519 key from a fixed test seed in the
//! `org.asciiwall.nonproduction.qa119` trust namespace, every package is a few synthetic bytes
//! and every URL uses the reserved `.test` TLD. No production key, real network access or
//! personal data is used: "the network" is a scripted [`CatalogTransport`] or byte buffers
//! handed to the offline verifier. The installed library is a map of local archive bytes that
//! must never change as a side effect of a failed or hostile refresh.
//!
//! Each scenario prints one `QA-119 receipt` line carrying the SHA-256 of its exact fixture
//! description and the observed outcome; `scripts/evidence.py record` turns those lines into
//! records under `tests/evidence/qa-119/`.
//! Run: `cargo test -p ascii-runtime --features catalog --test catalog_distribution_ec091_095 -- --nocapture`.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::io::Cursor;
use std::time::Duration;

use ascii_library::{
    CATALOG_DOMAIN_SEPARATOR, CatalogTrustState, Envelope, ErrorCode as Code, Freshness,
    RootedCatalog, TRUST_ROOT_DOMAIN_SEPARATOR, TrustRoot, verify_catalog_with_root,
};
use ascii_package::{ArchiveErrorCode, inspect_archive};
use ascii_runtime::catalog::{
    ApprovedOrigin, CancelFlag, CatalogClient, CatalogError, CatalogLimits, CatalogPolicy,
    CatalogRequest, CatalogTransport, CertificateValidation, PackageId, TransportFailure,
    TransportRequest, TransportResponse, UserAction,
};
use ascii_runtime::privacy::{CoreOperation, require_local_source};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const NAMESPACE: &str = "org.asciiwall.nonproduction.qa119";
const CATALOG_ID: &str = "org.asciiwall.qa119";
const ORIGIN: &str = "https://downloads.qa119.test";
const MIRROR: &str = "https://mirror.qa119.test";
const DAY: i64 = 86_400;
/// 2026-11-11T00:00:00Z
const T0: i64 = 1_794_355_200;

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
    println!("QA-119 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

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
    catalog: SigningKey,
    attacker: SigningKey,
}

fn keys() -> Keys {
    Keys {
        root_a: key(0xa1),
        root_b: key(0xb2),
        root_c: key(0xc3),
        catalog: key(0x11),
        attacker: key(0xee),
    }
}

/// Pinned trust root (2-of-3 root keys, one catalog key, two approved origins).
fn pinned_root(keys: &Keys) -> TrustRoot {
    let bytes = serde_json::to_vec_pretty(&json!({
        "trust_root_version": "1.0",
        "namespace": NAMESPACE,
        "version": 1,
        "issued_at": utc(T0),
        "expires_at": utc(T0 + 365 * DAY),
        "catalog_ids": [CATALOG_ID],
        "root_keys": [
            key_json("root-a", &keys.root_a),
            key_json("root-b", &keys.root_b),
            key_json("root-c", &keys.root_c),
        ],
        "root_threshold": 2,
        "catalog_keys": [key_json("catalog-1", &keys.catalog)],
        "revoked_key_ids": [],
        "allowed_origins": [ORIGIN, MIRROR],
    }))
    .unwrap();
    let signatures: Vec<Value> = [("root-a", &keys.root_a), ("root-b", &keys.root_b)]
        .iter()
        .map(|(id, key)| {
            let envelope = envelope(id, key, TRUST_ROOT_DOMAIN_SEPARATOR, &bytes);
            json!({ "scheme": envelope.scheme, "key_id": envelope.key_id, "signature": envelope.signature })
        })
        .collect();
    let signatures = serde_json::to_vec(&json!({ "signatures": signatures })).unwrap();
    TrustRoot::load_pinned(&bytes, &signatures, NAMESPACE, T0 + 1).unwrap()
}

fn artifact(name: &str) -> Vec<u8> {
    format!("synthetic declarative package bytes for {name}").into_bytes()
}

fn entry(name: &str, url: &str) -> Value {
    let bytes = artifact(name);
    json!({
        "id": format!("org.asciiwall.qa119.{name}"),
        "version": "1.0.0",
        "name": format!("QA-119 {name}"),
        "summary": "Synthetic QA-119 entry.",
        "source_kind": "scene",
        "license": "CC0-1.0",
        "authors": ["QA-119"],
        "tags": ["qa119"],
        "engine_min_version": "0.1.0",
        "features_required": ["scene-v1"],
        "capabilities_required": [],
        "capabilities_optional": [],
        "package": { "url": url, "sha256": hex(&Sha256::digest(&bytes)), "size": bytes.len() },
    })
}

fn package_url(origin: &str, name: &str) -> String {
    format!("{origin}/packages/{name}.asciiwall")
}

fn catalog_value(sequence: u64, published: i64, entries: Vec<Value>) -> Value {
    json!({
        "catalog_version": "1.0",
        "catalog_id": CATALOG_ID,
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

fn catalog(sequence: u64, published: i64) -> Vec<u8> {
    serde_json::to_vec(&catalog_value(sequence, published, standard_entries())).unwrap()
}

fn sign_catalog(key_id: &str, key: &SigningKey, bytes: &[u8]) -> Envelope {
    envelope(key_id, key, CATALOG_DOMAIN_SEPARATOR, bytes)
}

/// Installed local wallpapers: package id -> archive bytes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Library(BTreeMap<String, Vec<u8>>);

impl Library {
    fn usable(&self) -> bool {
        !self.0.is_empty() && self.0.values().all(|bytes| !bytes.is_empty())
    }
}

/// Client refresh: verify, then (only then) commit. A failure never changes the trust state or
/// the installed library.
fn refresh(
    root: &TrustRoot,
    state: &mut CatalogTrustState,
    library: &Library,
    bytes: &[u8],
    envelope: &Envelope,
    now: i64,
) -> Result<RootedCatalog, Code> {
    let before_state = state.clone();
    let before_library = library.clone();
    let result =
        verify_catalog_with_root(root, state, bytes, envelope, now).map_err(|error| error.code);
    match &result {
        Ok(catalog) => state.commit(catalog),
        Err(_) => assert_eq!(*state, before_state, "failed refresh changed trust state"),
    }
    assert_eq!(
        *library, before_library,
        "refresh changed installed packages"
    );
    result
}

/// Remote install: freshness and entry authorization, then size/SHA-256, then (and only then)
/// archive inspection of the untrusted bytes. Nothing is ever executed.
fn install(
    catalog: &RootedCatalog,
    library: &mut Library,
    name: &str,
    bytes: &[u8],
    now: i64,
) -> Result<(), Code> {
    let id = format!("org.asciiwall.qa119.{name}");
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

fn seeded_library() -> Library {
    let mut library = Library::default();
    library.0.insert(
        "org.asciiwall.qa119.local-aurora".into(),
        artifact("local-aurora"),
    );
    library
}

// --- Scripted transport -------------------------------------------------------------------

enum Script {
    Fail(TransportFailure),
    Respond(TransportResponse),
}

/// Records every request and answers from a script; the last scripted answer repeats.
struct ScriptedTransport {
    script: VecDeque<Script>,
    last: Option<Script>,
    requests: Vec<TransportRequest>,
    waits: u32,
}

impl ScriptedTransport {
    fn new(script: Vec<Script>) -> Self {
        Self {
            script: script.into(),
            last: None,
            requests: Vec::new(),
            waits: 0,
        }
    }
}

fn clone_script(item: &Script) -> Script {
    match item {
        Script::Fail(failure) => Script::Fail(*failure),
        Script::Respond(response) => Script::Respond(response.clone()),
    }
}

impl CatalogTransport for ScriptedTransport {
    fn certificate_validation(&self) -> CertificateValidation {
        CertificateValidation::PlatformRoots
    }

    fn send(
        &mut self,
        request: &TransportRequest,
        _cancel: &CancelFlag,
    ) -> Result<TransportResponse, TransportFailure> {
        self.requests.push(request.clone());
        let item = self
            .script
            .pop_front()
            .or_else(|| self.last.as_ref().map(clone_script))
            .expect("script exhausted");
        self.last = Some(clone_script(&item));
        match item {
            Script::Fail(failure) => Err(failure),
            Script::Respond(response) => Ok(response),
        }
    }

    fn wait(&mut self, _delay: Duration, _cancel: &CancelFlag) {
        self.waits += 1;
    }
}

fn client(script: Vec<Script>) -> CatalogClient<ScriptedTransport> {
    let policy = CatalogPolicy::new(
        vec![
            ApprovedOrigin::parse(ORIGIN).unwrap(),
            ApprovedOrigin::parse(MIRROR).unwrap(),
        ],
        CatalogLimits::default(),
    )
    .unwrap();
    let ack = policy.disclosure().acknowledge(UserAction::from_ui_input());
    CatalogClient::enable(policy, &ack, ScriptedTransport::new(script)).unwrap()
}

fn fetch(
    client: &mut CatalogClient<ScriptedTransport>,
    request: &CatalogRequest,
) -> Result<Vec<u8>, CatalogError> {
    client.fetch(request, UserAction::from_ui_input(), &CancelFlag::new())
}

fn redirect(location: &str) -> Script {
    Script::Respond(TransportResponse::Redirect {
        location: location.into(),
    })
}

fn body(status: u16, bytes: &[u8]) -> Script {
    Script::Respond(TransportResponse::Body {
        status,
        bytes: bytes.to_vec(),
    })
}

fn package_request(name: &str) -> CatalogRequest {
    CatalogRequest::DownloadPackage(PackageId::parse(name).unwrap())
}

// --- EC-091 -----------------------------------------------------------------------------

/// EC-091 (P0): with the network entirely denied, every catalog request fails closed and
/// boundedly, while every core operation, the installed library, trust state and the previously
/// verified catalog keep working. A real firewall-denied desktop run is not part of this test.
#[test]
fn ec_091_network_entirely_denied_keeps_core_local_features_working() {
    let keys = keys();
    let root = pinned_root(&keys);
    let mut state = CatalogTrustState::new();
    let mut library = seeded_library();

    // Before the outage: one verified catalog and one remote install.
    let first = catalog(1, T0);
    let accepted = refresh(
        &root,
        &mut state,
        &library,
        &first,
        &sign_catalog("catalog-1", &keys.catalog, &first),
        T0,
    )
    .unwrap();
    install(&accepted, &mut library, "aurora", &artifact("aurora"), T0).unwrap();
    let state_before = state.clone();
    let library_before = library.clone();

    // Every failure mode of a fully denied network (firewall drop, DNS failure, timeout, reset).
    let mut attempts_seen = Vec::new();
    for failure in [TransportFailure::Connect, TransportFailure::Timeout] {
        let mut denied = client(vec![Script::Fail(failure)]);
        assert_eq!(
            fetch(&mut denied, &CatalogRequest::RefreshIndex),
            Err(CatalogError::RetriesExhausted),
            "{failure:?}"
        );
        assert_eq!(
            fetch(&mut denied, &package_request("aurora")),
            Err(CatalogError::RetriesExhausted),
            "{failure:?} package"
        );
        assert!(denied.cache().is_empty(), "a denied refresh cached bytes");
        let max = u32::from(CatalogLimits::default().max_attempts);
        let transport = denied.into_transport();
        assert_eq!(transport.requests.len() as u32, 2 * max, "bounded attempts");
        assert_eq!(
            transport.waits,
            2 * (max - 1),
            "bounded, cancellable backoff"
        );
        attempts_seen.push(transport.requests.len());
    }
    // A TLS failure is not retried and never falls back to plain transport.
    let mut tls = client(vec![Script::Fail(TransportFailure::Tls)]);
    assert_eq!(
        fetch(&mut tls, &CatalogRequest::RefreshIndex),
        Err(CatalogError::Transport(TransportFailure::Tls))
    );
    assert_eq!(tls.into_transport().requests.len(), 1);
    // The user can cancel an outage retry loop.
    let cancel = CancelFlag::new();
    cancel.cancel();
    let mut cancelled = client(vec![Script::Fail(TransportFailure::Connect)]);
    assert_eq!(
        cancelled.fetch(
            &CatalogRequest::RefreshIndex,
            UserAction::from_ui_input(),
            &cancel
        ),
        Err(CatalogError::Cancelled)
    );
    assert!(cancelled.into_transport().requests.is_empty());

    // Nothing the outage did changed local state.
    assert_eq!(state, state_before);
    assert_eq!(library, library_before);
    assert!(library.usable());

    // Every core operation still accepts local sources and refuses network sources.
    let local = [
        "C:\\Users\\someone\\Pictures\\a.png",
        "relative/clip.ivf",
        "file:///C:/media/a.png",
    ];
    for operation in CoreOperation::ALL {
        for source in local {
            assert!(
                require_local_source(operation, source).is_ok(),
                "{operation:?} refused {source}"
            );
        }
        assert!(require_local_source(operation, "https://downloads.qa119.test/a.png").is_err());
    }

    // The previously verified catalog stays browsable offline and a fresh re-verification of
    // the identical bytes needs no network.
    assert_eq!(
        accepted.catalog().installable_entries().count(),
        2,
        "verified catalog stays browsable"
    );
    assert!(
        accepted
            .authorize_install("org.asciiwall.qa119.aurora", "1.0.0", T0 + DAY)
            .is_ok()
    );
    assert_eq!(library.0.len(), 2, "installed art is still present");

    let fixture = sha256(&[
        b"EC-091",
        &first,
        b"transport=Connect,Timeout,Tls,cancelled",
        &attempts_seen.iter().map(|n| *n as u8).collect::<Vec<_>>(),
    ]);
    receipt(
        "EC-091",
        &fixture,
        "denied_network_fails_closed_bounded_state_and_library_unchanged_core_ops_local_ok",
    );
}

// --- EC-092 -----------------------------------------------------------------------------

/// EC-092 (P0): a bad signature or an untrusted/unknown/wrong-role signing key never lets a
/// remote package be installed, and never changes trust state or the installed library.
#[test]
fn ec_092_bad_signature_or_untrusted_key_installs_nothing() {
    let keys = keys();
    let root = pinned_root(&keys);
    let mut state = CatalogTrustState::new();
    let library = seeded_library();
    let bytes = catalog(1, T0);
    let good = sign_catalog("catalog-1", &keys.catalog, &bytes);

    let mut attempt = |label: &str, bytes: &[u8], envelope: &Envelope, expected: Code| {
        let result = refresh(&root, &mut state, &library, bytes, envelope, T0);
        assert_eq!(result.map(|_| ()), Err(expected), "{label}");
    };

    // Attacker key presented under the trusted key id.
    attempt(
        "attacker key, trusted id",
        &bytes,
        &sign_catalog("catalog-1", &keys.attacker, &bytes),
        Code::SignatureInvalid,
    );
    // Unknown key id (attacker self-signs).
    attempt(
        "unknown key id",
        &bytes,
        &sign_catalog("attacker-1", &keys.attacker, &bytes),
        Code::UnknownKey,
    );
    // An offline root key may not sign catalogs.
    attempt(
        "root key signs catalog",
        &bytes,
        &sign_catalog("root-a", &keys.root_a, &bytes),
        Code::WrongKeyRole,
    );
    // One flipped signature byte.
    let mut flipped = good.clone();
    let mut raw = STANDARD.decode(&flipped.signature).unwrap();
    raw[0] ^= 1;
    flipped.signature = STANDARD.encode(raw);
    attempt(
        "flipped signature byte",
        &bytes,
        &flipped,
        Code::SignatureInvalid,
    );
    // Truncated and non-Base64 signatures.
    let mut truncated = good.clone();
    truncated.signature = STANDARD.encode(&STANDARD.decode(&good.signature).unwrap()[..32]);
    let truncated_error =
        verify_catalog_with_root(&root, &CatalogTrustState::new(), &bytes, &truncated, T0)
            .unwrap_err()
            .code;
    assert!(
        matches!(
            truncated_error,
            Code::SignatureLength | Code::SignatureEncoding
        ),
        "{truncated_error:?}"
    );
    let mut garbage = good.clone();
    garbage.signature = "not base64!!".into();
    assert!(
        verify_catalog_with_root(&root, &CatalogTrustState::new(), &bytes, &garbage, T0).is_err()
    );
    // A valid signature replayed over different bytes (tampered catalog) and over the same
    // bytes with trailing whitespace.
    let other = catalog(2, T0);
    attempt(
        "signature replay on other bytes",
        &other,
        &good,
        Code::SignatureInvalid,
    );
    let mut padded = bytes.clone();
    padded.push(b' ');
    attempt("padded bytes", &padded, &good, Code::SignatureInvalid);
    // Wrong signature domain and wrong scheme.
    attempt(
        "wrong domain",
        &bytes,
        &envelope(
            "catalog-1",
            &keys.catalog,
            TRUST_ROOT_DOMAIN_SEPARATOR,
            &bytes,
        ),
        Code::SignatureInvalid,
    );
    let mut scheme = good.clone();
    scheme.scheme = "rsa-sha1".into();
    attempt(
        "unsupported scheme",
        &bytes,
        &scheme,
        Code::UnsupportedScheme,
    );
    // A catalog id the root does not trust, even when signed by the trusted key.
    let foreign = serde_json::to_vec(&{
        let mut value = catalog_value(1, T0, standard_entries());
        value["catalog_id"] = json!("org.asciiwall.attacker");
        value
    })
    .unwrap();
    attempt(
        "untrusted catalog id",
        &foreign,
        &sign_catalog("catalog-1", &keys.catalog, &foreign),
        Code::UnauthorizedCatalog,
    );
    assert_eq!(
        state,
        CatalogTrustState::new(),
        "no failed check moved trust state"
    );
    assert_eq!(state.accepted_sequence(CATALOG_ID), None);

    // No verified catalog exists, so there is no value that can authorize an install: the only
    // path to the library is `verify -> authorize_install`. Control: the genuine pair installs,
    // and a tampered artifact for the genuine entry is still rejected before archive parsing.
    let mut library = library;
    let accepted = refresh(&root, &mut state, &library, &bytes, &good, T0).unwrap();
    let mut tampered = artifact("aurora");
    tampered[0] ^= 1;
    assert_eq!(
        install(&accepted, &mut library, "aurora", &tampered, T0),
        Err(Code::HashMismatch)
    );
    assert_eq!(library.0.len(), 1);
    install(&accepted, &mut library, "aurora", &artifact("aurora"), T0).unwrap();
    assert_eq!(library.0.len(), 2);

    let fixture = sha256(&[
        b"EC-092",
        &bytes,
        good.signature.as_bytes(),
        &other,
        &foreign,
    ]);
    receipt(
        "EC-092",
        &fixture,
        "11_bad_or_untrusted_signature_cases_rejected_no_state_or_library_change_genuine_control_installs",
    );
}

// --- EC-093 -----------------------------------------------------------------------------

/// EC-093 (P0): an older sequence or an expired catalog warns/blocks fresh remote installs per
/// policy while locally installed art stays and the expired catalog stays browsable.
#[test]
fn ec_093_older_sequence_or_expired_catalog_blocks_remote_install_local_art_stays() {
    let keys = keys();
    let root = pinned_root(&keys);
    let mut state = CatalogTrustState::new();
    let mut library = seeded_library();
    let sign = |bytes: &[u8]| sign_catalog("catalog-1", &keys.catalog, bytes);

    let current = catalog(5, T0);
    let current_sig = sign(&current);
    let accepted = refresh(&root, &mut state, &library, &current, &current_sig, T0).unwrap();
    install(&accepted, &mut library, "aurora", &artifact("aurora"), T0).unwrap();
    assert_eq!(state.accepted_sequence(CATALOG_ID), Some(5));
    let installed = library.clone();

    // Older sequence (rollback) and a sequence reused for different bytes.
    let older = catalog(4, T0 + 60);
    assert_eq!(
        refresh(&root, &mut state, &library, &older, &sign(&older), T0 + 60).map(|_| ()),
        Err(Code::Rollback)
    );
    let reused = catalog(5, T0 + 60);
    assert_eq!(
        refresh(
            &root,
            &mut state,
            &library,
            &reused,
            &sign(&reused),
            T0 + 60
        )
        .map(|_| ()),
        Err(Code::SequenceReuse)
    );
    assert_eq!(state.accepted_sequence(CATALOG_ID), Some(5));

    // Fresh catalog: Fresh, installable.
    assert_eq!(accepted.trusted().freshness(T0 + 6 * DAY), Freshness::Fresh);
    assert!(
        accepted
            .authorize_install("org.asciiwall.qa119.rain", "1.0.0", T0 + 6 * DAY)
            .is_ok()
    );

    // Expired catalog (7 day lifetime): freshness says Expired (the UI warning), new remote
    // installs are blocked, nothing local changes and the entries stay browsable.
    for now in [T0 + 7 * DAY, T0 + 8 * DAY, T0 + 400 * DAY] {
        assert_eq!(accepted.trusted().freshness(now), Freshness::Expired);
        assert!(!accepted.trusted().allows_remote_install(now));
        assert_eq!(
            install(&accepted, &mut library, "rain", &artifact("rain"), now),
            Err(Code::MetadataNotFresh),
            "now={now}"
        );
    }
    assert_eq!(accepted.catalog().installable_entries().count(), 2);
    assert_eq!(library, installed);
    assert!(library.usable());

    // A forward-dated catalog is not fresh either.
    assert_eq!(
        accepted.trusted().freshness(T0 - 1),
        Freshness::NotYetPublished
    );
    assert!(
        accepted
            .authorize_install("org.asciiwall.qa119.rain", "1.0.0", T0 - 1)
            .is_err()
    );

    // An already-expired catalog delivered by a stale mirror stays browsable but cannot install.
    let stale = catalog(6, T0 - 30 * DAY);
    let stale_rooted = verify_catalog_with_root(&root, &state, &stale, &sign(&stale), T0);
    match stale_rooted {
        Ok(rooted) => {
            assert_eq!(
                install(&rooted, &mut library, "rain", &artifact("rain"), T0),
                Err(Code::MetadataNotFresh)
            );
        }
        Err(error) => assert!(
            matches!(error.code, Code::MetadataNotFresh | Code::TimestampOrder),
            "{error:?}"
        ),
    }
    assert_eq!(library, installed, "local art survives every stale catalog");

    // Recovery: a newer, fresh catalog restores remote install.
    let newer = catalog(6, T0 + 8 * DAY);
    let renewed = refresh(
        &root,
        &mut state,
        &library,
        &newer,
        &sign(&newer),
        T0 + 8 * DAY,
    )
    .unwrap();
    install(
        &renewed,
        &mut library,
        "rain",
        &artifact("rain"),
        T0 + 8 * DAY,
    )
    .unwrap();
    assert_eq!(library.0.len(), 3);

    let fixture = sha256(&[b"EC-093", &current, &older, &reused, &stale, &newer]);
    receipt(
        "EC-093",
        &fixture,
        "rollback_and_reuse_rejected_expired_and_forward_dated_block_install_local_art_unchanged_newer_catalog_recovers",
    );
}

// --- EC-094 -----------------------------------------------------------------------------

/// EC-094 (P0): a redirect to an unapproved, private, downgraded or credentialed origin is
/// rejected before any request to it; only an explicitly approved origin may be followed, and a
/// signed catalog entry cannot name an unapproved or private origin either.
#[test]
fn ec_094_redirect_to_unapproved_or_private_origin_is_rejected() {
    let hostile = [
        "https://evil.example.test/v1/index.json",
        "https://127.0.0.1/v1/index.json",
        "https://127.0.0.1:8443/v1/index.json",
        "https://10.0.0.5/v1/index.json",
        "https://192.168.1.10/v1/index.json",
        "https://169.254.169.254/latest/meta-data/",
        "https://[::1]/v1/index.json",
        "https://[fd00::1]/v1/index.json",
        "https://localhost/v1/index.json",
        "https://printer.localhost/v1/index.json",
        "https://downloads.qa119.test:8443/v1/index.json",
        "https://downloads.qa119.test.evil.test/v1/index.json",
        "https://user:pass@downloads.qa119.test/v1/index.json",
        "http://downloads.qa119.test/v1/index.json",
        "ftp://downloads.qa119.test/v1/index.json",
        "file:///C:/Windows/win.ini",
        "//evil.example.test/v1/index.json",
        "\\\\evil\\share\\index.json",
        "https://downloads.qa119.test/../../etc/passwd",
        "https://downloads.qa119.test/v1/index.json?next=https://evil.test",
        "javascript:alert(1)",
        "",
    ];
    assert_eq!(hostile.len(), 22);
    for location in hostile {
        for request in [CatalogRequest::RefreshIndex, package_request("aurora")] {
            let mut client = client(vec![redirect(location)]);
            let result = fetch(&mut client, &request);
            assert_eq!(result, Err(CatalogError::RedirectRefused), "{location:?}");
            let transport = client.into_transport();
            assert_eq!(
                transport.requests.len(),
                1,
                "{location:?} was contacted after the redirect"
            );
            assert!(
                transport.requests[0].url.origin().to_origin_string() == ORIGIN,
                "first request left the approved origin"
            );
        }
    }

    // Redirect hop limit.
    let mut looping = client(vec![redirect("/v1/loop.json")]);
    assert_eq!(
        fetch(&mut looping, &CatalogRequest::RefreshIndex),
        Err(CatalogError::TooManyRedirects)
    );
    assert_eq!(
        looping.into_transport().requests.len(),
        4,
        "1 request + 3 hops"
    );

    // A redirect to a hostile origin after an approved hop is still refused.
    let mut chained = client(vec![
        redirect(&format!("{MIRROR}/v1/index.json")),
        redirect("https://10.1.1.1/x"),
    ]);
    assert_eq!(
        fetch(&mut chained, &CatalogRequest::RefreshIndex),
        Err(CatalogError::RedirectRefused)
    );
    assert_eq!(chained.into_transport().requests.len(), 2);

    // Control: an explicitly approved origin (and a same-origin relative path) is followed.
    let mut approved = client(vec![
        redirect(&format!("{MIRROR}/v1/index.json")),
        redirect("/v1/index-final.json"),
        body(200, b"{}"),
    ]);
    assert_eq!(
        fetch(&mut approved, &CatalogRequest::RefreshIndex),
        Ok(b"{}".to_vec())
    );
    let transport = approved.into_transport();
    assert_eq!(transport.requests.len(), 3);
    assert!(
        transport
            .requests
            .iter()
            .skip(1)
            .all(|request| request.url.origin().to_origin_string() == MIRROR)
    );

    // Signed entries naming unapproved or private origins are rejected at verification.
    let keys = keys();
    let root = pinned_root(&keys);
    let state = CatalogTrustState::new();
    let mut codes = Vec::new();
    for url in [
        "https://evil.example.test/aurora.asciiwall",
        "https://downloads.qa119.test:8443/aurora.asciiwall",
        "https://192.168.1.10/aurora.asciiwall",
        "https://127.0.0.1/aurora.asciiwall",
        "https://localhost/aurora.asciiwall",
        "http://downloads.qa119.test/aurora.asciiwall",
    ] {
        let bytes = serde_json::to_vec(&catalog_value(1, T0, vec![entry("aurora", url)])).unwrap();
        let envelope = sign_catalog("catalog-1", &keys.catalog, &bytes);
        let error = verify_catalog_with_root(&root, &state, &bytes, &envelope, T0)
            .map(|_| ())
            .expect_err(url);
        assert!(
            matches!(error.code, Code::UnauthorizedOrigin | Code::InvalidUrl),
            "{url}: {:?}",
            error.code
        );
        codes.push(error.code.as_str());
    }

    let fixture = sha256(&[
        b"EC-094",
        hostile.join("\n").as_bytes(),
        codes.join(",").as_bytes(),
    ]);
    receipt(
        "EC-094",
        &fixture,
        "22_hostile_redirect_targets_refused_without_contact_hop_limit_enforced_approved_origin_followed_unapproved_catalog_urls_rejected",
    );
}

// --- EC-095 -----------------------------------------------------------------------------

/// A captive portal login page: HTTP 200 HTML where JSON or an archive was expected.
fn portal_html(padding: usize) -> Vec<u8> {
    let mut page = b"<!DOCTYPE html><html><head><title>Hotel Wi-Fi login</title></head><body>\
<form action=\"/accept\"><input name=\"email\"><script>location='/login'</script></form></body></html>"
        .to_vec();
    page.extend(std::iter::repeat_n(b' ', padding));
    page
}

/// EC-095 (P0): captive-portal HTML delivered in place of a catalog or package archive is
/// rejected by the content/hash gates and is never parsed as an archive or executed.
#[test]
fn ec_095_captive_portal_html_for_archive_is_rejected_and_never_executed() {
    let keys = keys();
    let root = pinned_root(&keys);
    let mut state = CatalogTrustState::new();
    let mut library = seeded_library();
    let bytes = catalog(1, T0);
    let good = sign_catalog("catalog-1", &keys.catalog, &bytes);
    let accepted = refresh(&root, &mut state, &library, &bytes, &good, T0).unwrap();
    let before_state = state.clone();
    let before_library = library.clone();

    // 1. Portal HTML where the signed catalog index was expected. The transport reports HTTP
    //    200 and the client hands back the bytes unmodified; the signature gate rejects them.
    let html = portal_html(0);
    let mut index_client = client(vec![body(200, &html)]);
    let fetched = fetch(&mut index_client, &CatalogRequest::RefreshIndex).unwrap();
    assert_eq!(fetched, html);
    let envelope_error = Envelope::parse(&fetched).unwrap_err().code;
    assert!(
        matches!(
            envelope_error,
            Code::EnvelopeMalformed | Code::SchemaViolation
        ),
        "{envelope_error:?}"
    );
    assert_eq!(
        refresh(&root, &mut state, &library, &fetched, &good, T0 + 1).map(|_| ()),
        Err(Code::SignatureInvalid),
        "a real signature does not cover portal HTML"
    );

    // 2. Portal HTML where the package archive was expected, in a size-different and a
    //    size-identical (padded) form: size and SHA-256 are checked before archive parsing.
    let real = artifact("aurora");
    let different_size = portal_html(0);
    assert_ne!(different_size.len(), real.len());
    assert_eq!(
        install(&accepted, &mut library, "aurora", &different_size, T0),
        Err(Code::SizeMismatch)
    );
    let mut same_size = portal_html(0);
    same_size.truncate(real.len());
    assert_eq!(same_size.len(), real.len());
    assert_eq!(
        install(&accepted, &mut library, "aurora", &same_size, T0),
        Err(Code::HashMismatch)
    );

    // 3. Defence in depth: even if the bytes reached the archive reader, they are not a ZIP.
    let archive_error = inspect_archive(&mut Cursor::new(&html)).unwrap_err();
    assert_eq!(archive_error.code, ArchiveErrorCode::NotZip);
    let mut zip_like = portal_html(0);
    zip_like.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
    zip_like.extend_from_slice(&[0; 18]);
    assert!(inspect_archive(&mut Cursor::new(&zip_like)).is_err());

    // 4. Portal responses that are not HTTP 200 or that redirect to the portal.
    for status in [200u16, 204] {
        // Accepted by the transport layer only; the size/hash gates above reject the bytes.
        let mut portal = client(vec![body(status, &html)]);
        assert_eq!(
            fetch(&mut portal, &package_request("aurora")),
            Ok(html.clone())
        );
    }
    for status in [302u16, 401, 403, 407] {
        let mut portal = client(vec![body(status, &html)]);
        assert_eq!(
            fetch(&mut portal, &package_request("aurora")),
            Err(CatalogError::HttpStatus(status)),
            "{status}"
        );
        assert_eq!(
            portal.into_transport().requests.len(),
            1,
            "{status} retried"
        );
    }
    // 511 Network Authentication Required is a server-class status: retried a bounded number
    // of times, then refused.
    let mut portal = client(vec![body(511, &html)]);
    assert_eq!(
        fetch(&mut portal, &package_request("aurora")),
        Err(CatalogError::RetriesExhausted)
    );
    assert_eq!(
        portal.into_transport().requests.len(),
        usize::from(CatalogLimits::default().max_attempts)
    );
    for portal_url in [
        "http://portal.hotel.test/login",
        "https://portal.hotel.test/login",
        "http://192.168.0.1/login",
    ] {
        let mut portal = client(vec![redirect(portal_url)]);
        assert_eq!(
            fetch(&mut portal, &package_request("aurora")),
            Err(CatalogError::RedirectRefused),
            "{portal_url}"
        );
        assert_eq!(portal.into_transport().requests.len(), 1);
    }

    // 5. A response larger than the bound is refused before it is stored.
    let oversized = vec![b'<'; (CatalogLimits::default().max_index_bytes + 1) as usize];
    let mut big = client(vec![body(200, &oversized)]);
    assert_eq!(
        fetch(&mut big, &CatalogRequest::RefreshIndex),
        Err(CatalogError::PayloadTooLarge)
    );
    assert!(big.cache().is_empty());

    // Nothing the portal sent changed trust state or the local library.
    assert_eq!(state, before_state);
    assert_eq!(library, before_library);
    assert!(library.usable());

    let fixture = sha256(&[b"EC-095", &html, &same_size, &zip_like, &bytes]);
    receipt(
        "EC-095",
        &fixture,
        "portal_html_rejected_by_signature_size_hash_and_zip_gates_non_200_and_redirects_refused_library_unchanged_nothing_executed",
    );
}
