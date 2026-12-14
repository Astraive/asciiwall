//! LIBAPP-004: exact-byte signed catalog verification. All keys are generated
//! test-only keys; hashes come from a real fixture file's bytes.
use ascii_library::*;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

const FIXTURE_MANIFEST: &[u8] = include_bytes!("../../ascii-package/tests/fixtures/manifest.json");
const KEY_ID: &str = "test-key-1";
// 2026-11-11T00:00:00Z and 2026-12-11T00:00:00Z
const PUBLISHED: i64 = 1_794_355_200;
const EXPIRES: i64 = 1_796_947_200;

fn signing_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn store(key: &SigningKey) -> TrustStore {
    let mut trust = TrustStore::new();
    trust
        .add_key(KEY_ID, key.verifying_key().to_bytes())
        .unwrap();
    trust
}

fn sign_with(key: &SigningKey, domain: &[u8], bytes: &[u8]) -> Envelope {
    let mut message = domain.to_vec();
    message.extend_from_slice(bytes);
    Envelope {
        scheme: "ed25519".into(),
        key_id: KEY_ID.into(),
        signature: STANDARD.encode(key.sign(&message).to_bytes()),
    }
}

fn sign(key: &SigningKey, bytes: &[u8]) -> Envelope {
    sign_with(key, CATALOG_DOMAIN_SEPARATOR, bytes)
}

fn real_hash() -> String {
    let digest = Sha256::digest(FIXTURE_MANIFEST);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn entry(id: &str, version: &str) -> String {
    format!(
        r#"{{"id":"{id}","version":"{version}","name":"Matrix Rain - Documentation Fixture","summary":"A proposed built-in rain scene with optional passive click ripples; not a published wallpaper.","source_kind":"scene","license":"CC0-1.0","authors":["AsciiWall documentation example"],"tags":["procedural","rain","monochrome"],"engine_min_version":"0.1.0","features_required":["scene-v1"],"capabilities_required":[],"capabilities_optional":["pointer-buttons","pointer-position"],"package":{{"url":"https://downloads.asciiwall.test/{id}.asciiwall","sha256":"{}","size":{}}}}}"#,
        real_hash(),
        FIXTURE_MANIFEST.len()
    )
}

fn catalog_with(entries: &[String], published: &str, expires: &str, sequence: u64) -> String {
    format!(
        r#"{{"catalog_version":"1.0","catalog_id":"org.asciiwall.test","sequence":{sequence},"published_at":"{published}","expires_at":"{expires}","entries":[{}]}}"#,
        entries.join(",")
    )
}

fn good() -> String {
    catalog_with(
        &[entry("org.asciiwall.examples.matrix-rain", "1.0.0")],
        "2026-11-11T00:00:00Z",
        "2026-12-11T00:00:00Z",
        5,
    )
}

fn code(result: Result<TrustedCatalog, Error>) -> ErrorCode {
    result.expect_err("must reject").code
}

fn reject_signed(bytes: &str) -> ErrorCode {
    let key = signing_key(7);
    code(verify_catalog(
        bytes.as_bytes(),
        &sign(&key, bytes.as_bytes()),
        &store(&key),
    ))
}

#[test]
fn verify_catalog_accepts_exact_signed_bytes() {
    let key = signing_key(7);
    let bytes = good();
    let envelope = sign(&key, bytes.as_bytes());
    let trusted = verify_catalog(bytes.as_bytes(), &envelope, &store(&key)).unwrap();
    assert_eq!(trusted.key_id(), KEY_ID);
    assert_eq!(trusted.catalog().entries.len(), 1);
    println!("public key: {:02x?}", key.verifying_key().to_bytes());
    println!("signature: {}", envelope.signature);
    // Envelope document form parses to the same value.
    let doc = format!(
        r#"{{"scheme":"ed25519","key_id":"{KEY_ID}","signature":"{}"}}"#,
        envelope.signature
    );
    assert_eq!(Envelope::parse(doc.as_bytes()).unwrap(), envelope);
}

#[test]
fn verify_catalog_rejects_changed_bytes() {
    let key = signing_key(7);
    let bytes = good();
    let envelope = sign(&key, bytes.as_bytes());
    let trust = store(&key);
    for mutated in [
        format!("{bytes}\n"),
        format!(" {bytes}"),
        bytes.replacen("Matrix", "matrix", 1),
        bytes.replacen(":5,", ":6,", 1),
    ] {
        let result = verify_catalog(mutated.as_bytes(), &envelope, &trust);
        assert_eq!(code(result), ErrorCode::SignatureInvalid, "{mutated}");
    }
    let mut flipped = bytes.clone().into_bytes();
    *flipped.last_mut().unwrap() ^= 1;
    assert_eq!(
        code(verify_catalog(&flipped, &envelope, &trust)),
        ErrorCode::SignatureInvalid
    );
}

#[test]
fn verify_catalog_rejects_wrong_domain_and_key() {
    let key = signing_key(7);
    let bytes = good();
    let trust = store(&key);
    for domain in [
        &b"asciiwall-catalog-v1"[..],
        b"asciiwall-catalog-v2\0",
        b"asciiwall-catalog-v1\0\0",
        b"",
    ] {
        let envelope = sign_with(&key, domain, bytes.as_bytes());
        assert_eq!(
            code(verify_catalog(bytes.as_bytes(), &envelope, &trust)),
            ErrorCode::SignatureInvalid
        );
    }
    // Signed by a different key than the one trusted under KEY_ID.
    let other = signing_key(9);
    let envelope = sign(&other, bytes.as_bytes());
    assert_eq!(
        code(verify_catalog(bytes.as_bytes(), &envelope, &trust)),
        ErrorCode::SignatureInvalid
    );
    // Unknown key id.
    let mut unknown = sign(&key, bytes.as_bytes());
    unknown.key_id = "other-key".into();
    assert_eq!(
        code(verify_catalog(bytes.as_bytes(), &unknown, &trust)),
        ErrorCode::UnknownKey
    );
    // Empty trust store trusts nothing.
    let envelope = sign(&key, bytes.as_bytes());
    assert_eq!(
        code(verify_catalog(
            bytes.as_bytes(),
            &envelope,
            &TrustStore::new()
        )),
        ErrorCode::UnknownKey
    );
}

#[test]
fn verify_catalog_rejects_malformed_envelopes() {
    let key = signing_key(7);
    let bytes = good();
    let trust = store(&key);
    let valid = sign(&key, bytes.as_bytes());
    let raw = STANDARD.decode(&valid.signature).unwrap();
    let with_len = |len: usize| {
        let mut sig = raw.clone();
        sig.resize(len, 0);
        Envelope {
            signature: STANDARD.encode(sig),
            ..valid.clone()
        }
    };
    assert_eq!(
        code(verify_catalog(bytes.as_bytes(), &with_len(63), &trust)),
        ErrorCode::SignatureLength
    );
    assert_eq!(
        code(verify_catalog(bytes.as_bytes(), &with_len(65), &trust)),
        ErrorCode::SignatureLength
    );
    let bad_text = |text: &str| Envelope {
        signature: text.into(),
        ..valid.clone()
    };
    for text in [
        "",
        "not base64!",
        &valid.signature[..87],
        &valid.signature.replace('=', ""),
        &format!("{}\n", valid.signature),
    ] {
        assert!(
            matches!(
                code(verify_catalog(bytes.as_bytes(), &bad_text(text), &trust)),
                ErrorCode::SignatureEncoding | ErrorCode::SignatureLength
            ),
            "{text:?}"
        );
    }
    assert_eq!(
        code(verify_catalog(
            bytes.as_bytes(),
            &bad_text(&"A".repeat(5000)),
            &trust
        )),
        ErrorCode::SignatureLength
    );
    let scheme = Envelope {
        scheme: "ed448".into(),
        ..valid.clone()
    };
    assert_eq!(
        code(verify_catalog(bytes.as_bytes(), &scheme, &trust)),
        ErrorCode::UnsupportedScheme
    );
    for key_id in ["", "UPPER", "has space", &"k".repeat(65)] {
        let envelope = Envelope {
            key_id: key_id.into(),
            ..valid.clone()
        };
        assert_eq!(
            code(verify_catalog(bytes.as_bytes(), &envelope, &trust)),
            ErrorCode::InvalidKeyId
        );
    }
    // Document-level envelope parsing.
    let s = &valid.signature;
    for doc in [
        format!(r#"{{"scheme":"ed25519","key_id":"{KEY_ID}"}}"#),
        format!(r#"{{"scheme":"ed25519","key_id":"{KEY_ID}","signature":"{s}","extra":1}}"#),
        format!(
            r#"{{"scheme":"ed25519","scheme":"ed25519","key_id":"{KEY_ID}","signature":"{s}"}}"#
        ),
        format!(r#"{{"scheme":"ed25519","key_id":"a","key_id":"{KEY_ID}","signature":"{s}"}}"#),
        format!(r#"[{{"scheme":"ed25519","key_id":"{KEY_ID}","signature":"{s}"}}]"#),
        "not json".into(),
    ] {
        assert_eq!(
            Envelope::parse(doc.as_bytes()).unwrap_err().code,
            ErrorCode::EnvelopeMalformed,
            "{doc}"
        );
    }
    let huge = format!(
        r#"{{"scheme":"ed25519","key_id":"{KEY_ID}","signature":"{s}","pad":"{}"}}"#,
        "x".repeat(2000)
    );
    assert_eq!(
        Envelope::parse(huge.as_bytes()).unwrap_err().code,
        ErrorCode::EnvelopeTooLarge
    );
}

#[test]
fn verify_catalog_rejects_weak_trust_keys() {
    let mut trust = TrustStore::new();
    let mut identity = [0u8; 32];
    identity[0] = 1; // small-order point (identity)
    assert_eq!(
        trust.add_key(KEY_ID, identity).unwrap_err().code,
        ErrorCode::InvalidTrustKey
    );
    assert_eq!(
        trust.add_key("BAD ID", [1; 32]).unwrap_err().code,
        ErrorCode::InvalidKeyId
    );
}

#[test]
fn verify_catalog_rejects_duplicate_keys_and_extra_fields() {
    let base = good();
    let dup_top = base.replacen(r#""sequence":5,"#, r#""sequence":5,"sequence":6,"#, 1);
    assert_eq!(reject_signed(&dup_top), ErrorCode::JsonMalformed);
    let dup_entry = base.replacen(
        r#""name":"Matrix Rain - Documentation Fixture","#,
        r#""name":"Matrix Rain - Documentation Fixture","name":"Other","#,
        1,
    );
    assert_eq!(reject_signed(&dup_entry), ErrorCode::JsonMalformed);
    let dup_nested = base.replacen(r#""size":"#, r#""size":1,"size":"#, 1);
    assert_eq!(reject_signed(&dup_nested), ErrorCode::JsonMalformed);
    // Closed schema: a catalog cannot smuggle keys, permissions, channels or paths.
    for (needle, extra) in [
        (
            "\"catalog_version\"",
            r#""trusted_keys":["x"],"catalog_version""#,
        ),
        ("\"license\"", r#""permissions":["window-state"],"license""#),
        ("\"license\"", r#""local_path":"C:/x","license""#),
        ("\"package\":{", r#""package":{"update_channel":"x","#),
    ] {
        let mutated = base.replacen(needle, extra, 1);
        assert_eq!(reject_signed(&mutated), ErrorCode::JsonMalformed, "{extra}");
    }
    assert_eq!(
        reject_signed(&base.replacen("\"1.0\"", "\"2.0\"", 1)),
        ErrorCode::SchemaViolation
    );
    assert_eq!(reject_signed("not json"), ErrorCode::JsonMalformed);
    assert_eq!(
        reject_signed(&base.replacen("\"sequence\":5", "\"sequence\":0", 1)),
        ErrorCode::SchemaViolation
    );
    assert_eq!(
        reject_signed(&base.replacen("\"sequence\":5", "\"sequence\":-1", 1)),
        ErrorCode::JsonMalformed
    );
    assert_eq!(
        reject_signed(&base.replacen("\"sequence\":5", "\"sequence\":5.0", 1)),
        ErrorCode::JsonMalformed
    );
}

#[test]
fn verify_catalog_rejects_non_utf8_and_deep_json() {
    let key = signing_key(7);
    let bytes = [b'{', 0xff, 0xfe, b'}'];
    assert_eq!(
        code(verify_catalog(&bytes, &sign(&key, &bytes), &store(&key))),
        ErrorCode::CatalogNotUtf8
    );
    let deep = format!("{}{}", "[".repeat(9), "]".repeat(9));
    assert_eq!(reject_signed(&deep), ErrorCode::JsonTooDeep);
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    assert_eq!(reject_signed(&deep), ErrorCode::JsonTooDeep);
}

#[test]
fn verify_catalog_enforces_byte_bound() {
    let key = signing_key(7);
    let trust = store(&key);
    let mut equal = good().into_bytes();
    equal.resize(MAX_CATALOG_BYTES, b' ');
    assert_eq!(equal.len(), 16 * 1024 * 1024);
    verify_catalog(&equal, &sign(&key, &equal), &trust).expect("exactly 16 MiB verifies");
    equal.push(b' ');
    let envelope = sign(&key, &equal);
    assert_eq!(
        code(verify_catalog(&equal, &envelope, &trust)),
        ErrorCode::CatalogTooLarge
    );
    // Rejected on size before any signature work: a garbage envelope gives the same code.
    let garbage = Envelope {
        scheme: "x".into(),
        key_id: "".into(),
        signature: String::new(),
    };
    assert_eq!(
        code(verify_catalog(&equal, &garbage, &trust)),
        ErrorCode::CatalogTooLarge
    );
}

#[test]
fn verify_catalog_enforces_entry_bound() {
    let key = signing_key(7);
    let trust = store(&key);
    let many = |count: usize| {
        let entries: Vec<String> = (0..count)
            .map(|i| entry(&format!("org.example.pkg-{i}"), "1.0.0"))
            .collect();
        catalog_with(&entries, "2026-11-11T00:00:00Z", "2026-12-11T00:00:00Z", 1)
    };
    let equal = many(MAX_CATALOG_ENTRIES);
    assert!(equal.len() < MAX_CATALOG_BYTES);
    let trusted = verify_catalog(equal.as_bytes(), &sign(&key, equal.as_bytes()), &trust).unwrap();
    assert_eq!(trusted.catalog().entries.len(), 10_000);
    let over = many(MAX_CATALOG_ENTRIES + 1);
    assert_eq!(
        code(verify_catalog(
            over.as_bytes(),
            &sign(&key, over.as_bytes()),
            &trust
        )),
        ErrorCode::TooManyEntries
    );
}

#[test]
fn verify_catalog_validates_timestamps() {
    let e = [entry("org.asciiwall.examples.matrix-rain", "1.0.0")];
    let with = |published: &str, expires: &str| catalog_with(&e, published, expires, 1);
    let ok_pub = "2026-11-11T00:00:00Z";
    assert_eq!(
        reject_signed(&with("2026-12-11T00:00:00Z", "2026-11-11T00:00:00Z")),
        ErrorCode::TimestampOrder
    );
    assert_eq!(
        reject_signed(&with(ok_pub, ok_pub)),
        ErrorCode::TimestampOrder
    );
    for bad in [
        "2026-02-30T00:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-11-11T24:00:00Z",
        "2026-11-11T00:60:00Z",
        "2026-11-11T23:59:60Z",
        "2025-02-29T00:00:00Z",
        "2026-11-11T00:00:00+00:00",
        "2026-11-11T00:00:00",
        "2026-11-11 00:00:00Z",
        "2026-11-11T00:00:00z",
        "2026-11-11T00:00:00.Z",
        "2026-1-11T00:00:00Z",
        "",
    ] {
        assert_eq!(
            reject_signed(&with(bad, "2027-01-01T00:00:00Z")),
            ErrorCode::InvalidTimestamp,
            "{bad}"
        );
        assert_eq!(
            reject_signed(&with(ok_pub, bad)),
            ErrorCode::InvalidTimestamp,
            "{bad}"
        );
    }
    let key = signing_key(7);
    for good_stamp in ["2028-02-29T00:00:00Z", "2026-12-12T00:00:00.123Z"] {
        let bytes = with(ok_pub, good_stamp);
        verify_catalog(
            bytes.as_bytes(),
            &sign(&key, bytes.as_bytes()),
            &store(&key),
        )
        .unwrap();
    }
}

#[test]
fn verify_catalog_rejects_semantic_violations() {
    let wrap = |entries: &[String]| {
        catalog_with(entries, "2026-11-11T00:00:00Z", "2026-12-11T00:00:00Z", 1)
    };
    let a = entry("org.asciiwall.examples.matrix-rain", "1.0.0");
    assert_eq!(
        reject_signed(&wrap(&[a.clone(), a.clone()])),
        ErrorCode::DuplicateEntry
    );
    let build = entry("org.asciiwall.examples.matrix-rain", "1.0.0+build7");
    assert_eq!(
        reject_signed(&wrap(&[a.clone(), build])),
        ErrorCode::DuplicateEntry
    );
    let next = entry("org.asciiwall.examples.matrix-rain", "1.0.1");
    let other = entry("org.asciiwall.examples.other", "1.0.0");
    let key = signing_key(7);
    let ok = wrap(&[a.clone(), next, other]);
    verify_catalog(ok.as_bytes(), &sign(&key, ok.as_bytes()), &store(&key)).unwrap();

    // Source/feature consistency.
    let image = a.replacen("\"scene\"", "\"image\"", 1);
    assert_eq!(
        reject_signed(&wrap(std::slice::from_ref(&image))),
        ErrorCode::SourceFeatureMismatch
    );
    let image_ok = image.replacen("[\"scene-v1\"]", "[]", 1);
    let image_ok_catalog = wrap(&[image_ok]);
    verify_catalog(
        image_ok_catalog.as_bytes(),
        &sign(&key, image_ok_catalog.as_bytes()),
        &store(&key),
    )
    .unwrap();
    let scene_without = a.replacen("[\"scene-v1\"]", "[]", 1);
    assert_eq!(
        reject_signed(&wrap(&[scene_without])),
        ErrorCode::SourceFeatureMismatch
    );
    let kind = a.replacen("\"scene\"", "\"gif\"", 1);
    assert_eq!(reject_signed(&wrap(&[kind])), ErrorCode::JsonMalformed);
    for kind in ["scene", "image", "video", "ascii-clip", "rendered-video"] {
        let candidate = a.replacen("\"scene\"", &format!("\"{kind}\""), 1);
        let features = if kind == "scene" {
            candidate
        } else {
            candidate.replacen("[\"scene-v1\"]", "[]", 1)
        };
        let bytes = wrap(&[features]);
        verify_catalog(
            bytes.as_bytes(),
            &sign(&key, bytes.as_bytes()),
            &store(&key),
        )
        .unwrap();
    }

    // Syntax and bounds.
    for (from, to) in [
        ("org.asciiwall.examples.matrix-rain", "Bad_Id"),
        ("org.asciiwall.examples.matrix-rain", "single"),
        ("org.asciiwall.examples.matrix-rain", "org..double"),
        ("\"1.0.0\"", "\"1.0\""),
        ("\"1.0.0\"", "\"01.0.0\""),
        ("\"0.1.0\"", "\"latest\""),
        ("\"procedural\"", "\"Not A Tag\""),
        ("\"pointer-buttons\"", "\"Pointer\""),
        ("\"Matrix Rain - Documentation Fixture\"", "\"\""),
        (
            "\"Matrix Rain - Documentation Fixture\"",
            "\"bad\\u0007name\"",
        ),
        (
            "\"capabilities_required\":[]",
            "\"capabilities_required\":[\"pointer-buttons\"]",
        ),
        ("\"pointer-buttons\"", "\"x\",\"x\""),
    ] {
        let mutated = a.replacen(from, to, 1);
        assert_eq!(
            reject_signed(&wrap(&[mutated])),
            ErrorCode::SchemaViolation,
            "{from}->{to}"
        );
    }
    let url = |value: &str| {
        let host = "https://downloads.asciiwall.test/org.asciiwall.examples.matrix-rain.asciiwall";
        a.replacen(host, value, 1)
    };
    for bad in [
        "http://downloads.asciiwall.test/x",
        "https://user:pw@downloads.asciiwall.test/x",
        "https://",
        "https:///x",
        "https://host/a b",
        "ftp://host/x",
        "https://host\\\\x",
        &format!("https://host/{}", "a".repeat(2048)),
    ] {
        assert_eq!(
            reject_signed(&wrap(&[url(bad)])),
            ErrorCode::InvalidUrl,
            "{bad}"
        );
    }
    let hash = real_hash();
    for bad in [
        hash.to_uppercase(),
        hash[..63].to_string(),
        format!("{hash}0"),
        "g".repeat(64),
    ] {
        assert_eq!(
            reject_signed(&wrap(&[a.replacen(&hash, &bad, 1)])),
            ErrorCode::SchemaViolation,
            "{bad}"
        );
    }
    let size = format!("\"size\":{}", FIXTURE_MANIFEST.len());
    for bad in ["\"size\":0", "\"size\":1073741825", "\"size\":-4"] {
        let code = reject_signed(&wrap(&[a.replacen(&size, bad, 1)]));
        assert!(
            matches!(code, ErrorCode::SchemaViolation | ErrorCode::JsonMalformed),
            "{bad}"
        );
    }
    let max = a.replacen(&size, "\"size\":1073741824", 1);
    let bytes = wrap(&[max]);
    verify_catalog(
        bytes.as_bytes(),
        &sign(&key, bytes.as_bytes()),
        &store(&key),
    )
    .unwrap();
    // Required fields.
    let missing = a.replacen("\"license\":\"CC0-1.0\",", "", 1);
    assert_eq!(reject_signed(&wrap(&[missing])), ErrorCode::JsonMalformed);
    // Optional preview is validated like a package file.
    let preview = a.replacen(
        "}}",
        &format!("}},\"preview\":{{\"url\":\"http://x\",\"sha256\":\"{hash}\",\"size\":5}}}}"),
        1,
    );
    assert_eq!(reject_signed(&wrap(&[preview])), ErrorCode::InvalidUrl);
}

#[test]
fn verify_catalog_separates_rollback_and_freshness() {
    let key = signing_key(7);
    let bytes = good(); // sequence 5
    let envelope = sign(&key, bytes.as_bytes());
    let mut trust = store(&key);
    trust.set_accepted_sequence("org.asciiwall.test", 6);
    assert_eq!(
        code(verify_catalog(bytes.as_bytes(), &envelope, &trust)),
        ErrorCode::Rollback
    );
    trust.set_accepted_sequence("org.asciiwall.test", 2); // never lowers
    assert_eq!(trust.accepted_sequence("org.asciiwall.test"), Some(6));
    let mut trust = store(&key);
    trust.set_accepted_sequence("org.asciiwall.test", 5);
    trust.set_accepted_sequence("org.other", 99);
    let trusted = verify_catalog(bytes.as_bytes(), &envelope, &trust)
        .expect("equal sequence is not a rollback");

    // Cryptographic trust is independent of freshness: expired still verifies.
    assert_eq!(trusted.freshness(PUBLISHED - 1), Freshness::NotYetPublished);
    assert_eq!(trusted.freshness(PUBLISHED), Freshness::Fresh);
    assert_eq!(trusted.freshness(EXPIRES - 1), Freshness::Fresh);
    assert_eq!(trusted.freshness(EXPIRES), Freshness::Expired);
    assert!(trusted.allows_remote_install(PUBLISHED + 10));
    assert!(!trusted.allows_remote_install(EXPIRES + 1));
    assert!(!trusted.allows_remote_install(PUBLISHED - 1));
    // Expired metadata remains browsable.
    assert_eq!(trusted.catalog().entries.len(), 1);
}

#[test]
fn verify_catalog_flags_documentation_placeholders() {
    let key = signing_key(7);
    let real = entry("org.asciiwall.examples.matrix-rain", "1.0.0");
    let placeholder = real
        .replacen(&real_hash(), &"a".repeat(64), 1)
        .replacen(
            "org.asciiwall.examples.matrix-rain",
            "org.asciiwall.examples.doc",
            1,
        )
        .replace("downloads.asciiwall.test", "example.invalid");
    let bytes = catalog_with(
        &[real, placeholder],
        "2026-11-11T00:00:00Z",
        "2026-12-11T00:00:00Z",
        1,
    );
    let trusted = verify_catalog(
        bytes.as_bytes(),
        &sign(&key, bytes.as_bytes()),
        &store(&key),
    )
    .unwrap();
    let flags: Vec<bool> = trusted
        .catalog()
        .entries
        .iter()
        .map(CatalogEntry::is_documentation_placeholder)
        .collect();
    assert_eq!(flags, [false, true]);
    let installable: Vec<&str> = trusted
        .catalog()
        .installable_entries()
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(installable, ["org.asciiwall.examples.matrix-rain"]);
}

#[test]
fn verify_catalog_errors_are_sanitized_and_stable() {
    let secret = "SECRET-TOKEN-xyz";
    let bytes = good().replacen("org.asciiwall.examples.matrix-rain", secret, 1);
    let key = signing_key(7);
    let error = verify_catalog(
        bytes.as_bytes(),
        &sign(&key, bytes.as_bytes()),
        &store(&key),
    )
    .unwrap_err();
    assert_eq!(error.code.as_str(), "schema_violation");
    assert_eq!(error.location, "$.entries[0].id");
    assert!(!error.to_string().contains(secret));
}

#[test]
fn verify_catalog_pure_verifier_has_no_network_surface() {
    let manifest = include_str!("../Cargo.toml");
    for forbidden in [
        "reqwest",
        "hyper",
        "ureq",
        "curl",
        "tokio",
        "isahc",
        "surf",
        "attohttpc",
    ] {
        assert!(
            !manifest.contains(forbidden),
            "network crate {forbidden} in Cargo.toml"
        );
    }
    for source in [
        include_str!("../src/lib.rs"),
        include_str!("../src/catalog.rs"),
        include_str!("../src/trust.rs"),
    ] {
        for forbidden in [
            "std::net",
            "TcpStream",
            "UdpSocket",
            "std::fs",
            "std::process",
            "SystemTime",
            "Instant::now",
        ] {
            assert!(!source.contains(forbidden), "forbidden API {forbidden}");
        }
    }
}

#[test]
fn manifest_agreement_blocks_mismatched_downloaded_manifest() {
    let key = signing_key(7);
    let bytes = good();
    let trusted = verify_catalog(
        bytes.as_bytes(),
        &sign(&key, bytes.as_bytes()),
        &store(&key),
    )
    .unwrap();
    let entry = &trusted.catalog().entries[0];
    let manifest: ascii_package::Manifest = serde_json::from_slice(FIXTURE_MANIFEST).unwrap();
    entry
        .check_manifest_agreement(&manifest)
        .expect("fixture manifest agrees");
    let mut mutations: Vec<(ascii_package::Manifest, &str)> = Vec::new();
    let mut m = manifest.clone();
    m.id = "org.asciiwall.examples.evil".into();
    mutations.push((m, "$.id"));
    let mut m = manifest.clone();
    m.version = "1.0.1".into();
    mutations.push((m, "$.version"));
    let mut m = manifest.clone();
    m.license = "MIT".into();
    mutations.push((m, "$.license"));
    let mut m = manifest.clone();
    m.source = ascii_package::Source::Image {
        path: "a.png".into(),
    };
    mutations.push((m, "$.source_kind"));
    let mut m = manifest.clone();
    m.engine.min_version = "0.0.1".into();
    mutations.push((m, "$.engine_min_version"));
    let mut m = manifest.clone();
    m.engine.features_required.push("extra-feature".into());
    mutations.push((m, "$.features_required"));
    let mut m = manifest.clone();
    m.capabilities
        .required
        .push(ascii_package::Capability::WindowRectangles);
    mutations.push((m, "$.capabilities_required"));
    let mut m = manifest.clone();
    m.tags.push("sneaky".into());
    mutations.push((m, "$.tags"));
    for (mutated, location) in mutations {
        let error = entry.check_manifest_agreement(&mutated).unwrap_err();
        assert_eq!(error.code, ErrorCode::ManifestMismatch);
        assert_eq!(error.location, location);
    }
}

/// SEC-007: a catalog is data-only and can never switch on developer mode or carry
/// executable extension fields; the document is closed at every level.
#[test]
fn catalog_cannot_carry_developer_mode_or_executable_extension_fields() {
    let document = good();
    for (anchor, injected) in [
        // Catalog level.
        (
            "\"catalog_version\"",
            "\"developer_mode\":true,\"catalog_version\"",
        ),
        ("\"sequence\"", "\"allow_scripts\":true,\"sequence\""),
        // Entry level.
        ("\"version\":", "\"developer-mode\":true,\"version\":"),
        ("\"name\":", "\"wasm\":\"AGFzbQ==\",\"name\":"),
        // Remote file level.
        ("\"sha256\":", "\"command\":\"run\",\"sha256\":"),
    ] {
        let tampered = document.replacen(anchor, injected, 1);
        assert_ne!(tampered, document, "{anchor} must exist in the fixture");
        assert_eq!(
            reject_signed(&tampered),
            ErrorCode::JsonMalformed,
            "{injected}"
        );
    }
}

#[path = "catalog_trust_state/mod.rs"]
mod trust_state;

/// LIBAPP-005: with the network denied (here: no transport exists in this
/// default build), a previously verified catalog stays browsable after it
/// expires, but never authorizes a new remote install.
#[test]
fn offline_cached_catalog_remains_browsable_but_blocks_remote_install() {
    let key = signing_key(7);
    let bytes = catalog_with(
        &[entry("org.asciiwall.offline", "1.0.0")],
        "2026-11-11T00:00:00Z",
        "2026-12-11T00:00:00Z",
        1,
    );
    let envelope = sign(&key, bytes.as_bytes());
    let trusted = verify_catalog(bytes.as_bytes(), &envelope, &store(&key)).unwrap();
    assert_eq!(trusted.freshness(EXPIRES + 1), Freshness::Expired);
    assert!(!trusted.allows_remote_install(EXPIRES + 1));
    assert_eq!(trusted.catalog().entries.len(), 1);
    assert_eq!(
        trusted.catalog().entries[0].name,
        "Matrix Rain - Documentation Fixture"
    );
    assert!(trusted.catalog().installable_entries().count() <= 1);
}
