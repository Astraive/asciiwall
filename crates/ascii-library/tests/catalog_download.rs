//! LIBAPP-005: consent-gated downloader against an in-memory fixture origin.
//! The fake transport records every request; "TLS" is a typed transport error.
//! Keys are throwaway test keys in a non-production namespace.
#![cfg(feature = "online-catalog")]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ascii_library::*;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use sha2::{Digest, Sha256};

const NAMESPACE: &str = "org.asciiwall.nonproduction.download";
const CATALOG_ID: &str = "org.asciiwall.download";
const ORIGIN: &str = "https://downloads.fixture.test";
const OTHER: &str = "https://elsewhere.fixture.test";
const T0: i64 = 1_794_355_200;
const DAY: i64 = 86_400;
const PUBLIC: &str = "93.184.216.34";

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

fn sign(key: &SigningKey, id: &str, domain: &[u8], bytes: &[u8]) -> Envelope {
    Envelope {
        scheme: "ed25519".into(),
        key_id: id.into(),
        signature: STANDARD.encode(key.sign(&[domain, bytes].concat()).to_bytes()),
    }
}

fn package_bytes() -> Vec<u8> {
    (0..5000u32).map(|n| (n % 251) as u8).collect()
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn root() -> TrustRoot {
    let root_key = key(0xa1);
    let catalog_key = key(0x11);
    let key_json = |id: &str, key: &SigningKey| {
        json!({"key_id": id, "scheme": "ed25519",
               "public_key": STANDARD.encode(key.verifying_key().to_bytes())})
    };
    let bytes = serde_json::to_vec(&json!({
        "trust_root_version": "1.0",
        "namespace": NAMESPACE,
        "version": 1,
        "issued_at": utc(T0),
        "expires_at": utc(T0 + 365 * DAY),
        "catalog_ids": [CATALOG_ID],
        "root_keys": [key_json("root-a", &root_key)],
        "root_threshold": 1,
        "catalog_keys": [key_json("catalog-1", &catalog_key)],
        "revoked_key_ids": [],
        "allowed_origins": [ORIGIN],
    }))
    .unwrap();
    let envelope = sign(&root_key, "root-a", TRUST_ROOT_DOMAIN_SEPARATOR, &bytes);
    let signatures = serde_json::to_vec(&json!({"signatures": [
        {"scheme": envelope.scheme, "key_id": envelope.key_id, "signature": envelope.signature}
    ]}))
    .unwrap();
    TrustRoot::load_pinned(&bytes, &signatures, NAMESPACE, T0 + 1).unwrap()
}

fn package_url() -> String {
    format!("{ORIGIN}/packages/aurora.asciiwall")
}

fn preview_url() -> String {
    format!("{ORIGIN}/previews/aurora.png")
}

/// A PNG container header for a `width` x `height` image (enough for header inspection).
fn png_preview(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&13_u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bytes
}

fn preview_bytes() -> Vec<u8> {
    png_preview(64, 36)
}

fn rooted(package_size: u64, package_sha: &str, preview_size: u64) -> RootedCatalog {
    rooted_with_preview(
        package_size,
        package_sha,
        &hex(&preview_bytes()),
        preview_size,
    )
}

fn rooted_with_preview(
    package_size: u64,
    package_sha: &str,
    preview_sha: &str,
    preview_size: u64,
) -> RootedCatalog {
    let entry = json!({
        "id": "org.asciiwall.download.aurora",
        "version": "1.0.0",
        "name": "Aurora",
        "summary": "Fixture entry.",
        "source_kind": "scene",
        "license": "CC0-1.0",
        "authors": ["Fixture Author"],
        "tags": ["fixture"],
        "engine_min_version": "0.1.0",
        "features_required": ["scene-v1"],
        "capabilities_required": [],
        "capabilities_optional": [],
        "package": {"url": package_url(), "sha256": package_sha, "size": package_size},
        "preview": {"url": preview_url(), "sha256": preview_sha, "size": preview_size},
    });
    let bytes = serde_json::to_vec(&json!({
        "catalog_version": "1.0",
        "catalog_id": CATALOG_ID,
        "sequence": 1,
        "published_at": utc(T0),
        "expires_at": utc(T0 + 7 * DAY),
        "entries": [entry],
    }))
    .unwrap();
    let envelope = sign(&key(0x11), "catalog-1", CATALOG_DOMAIN_SEPARATOR, &bytes);
    verify_catalog_with_root(
        &root(),
        &CatalogTrustState::new(),
        &bytes,
        &envelope,
        T0 + 10,
    )
    .unwrap()
}

fn good_rooted() -> RootedCatalog {
    let bytes = package_bytes();
    rooted(
        bytes.len() as u64,
        &hex(&bytes),
        preview_bytes().len() as u64,
    )
}

const NOW: i64 = T0 + 100;
const ID: &str = "org.asciiwall.download.aurora";

struct Scripted {
    status: u16,
    content_length: Option<u64>,
    content_type: Option<String>,
    etag: Option<String>,
    content_range: Option<(u64, u64, Option<u64>)>,
    location: Option<String>,
    body: Vec<u8>,
    /// Fail the body read after this many bytes.
    break_after: Option<usize>,
}

impl Scripted {
    fn ok(body: &[u8]) -> Self {
        Self {
            status: 200,
            content_length: Some(body.len() as u64),
            content_type: Some("application/octet-stream".into()),
            etag: Some("\"v1\"".into()),
            content_range: None,
            location: None,
            body: body.to_vec(),
            break_after: None,
        }
    }

    fn redirect(location: &str) -> Self {
        Self {
            status: 302,
            location: Some(location.into()),
            ..Self::ok(b"")
        }
    }
}

struct Broken(Cursor<Vec<u8>>, usize);

impl Read for Broken {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.0.position() as usize >= self.1 {
            return Err(std::io::ErrorKind::ConnectionReset.into());
        }
        let limit = (self.1 - self.0.position() as usize).min(buf.len());
        self.0.read(&mut buf[..limit])
    }
}

#[derive(Clone, Debug)]
struct Logged {
    url: String,
    addr: IpAddr,
    range_start: Option<u64>,
    if_range: Option<String>,
}

#[derive(Default)]
struct Fake {
    dns: Mutex<BTreeMap<String, Vec<IpAddr>>>,
    script: Mutex<Vec<Result<Scripted, TransportError>>>,
    log: Arc<Mutex<Vec<Logged>>>,
    resolves: RefCell<usize>,
}

// Tests are single-threaded per Fake; Transport needs no Sync.
impl Transport for Fake {
    fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, TransportError> {
        *self.resolves.borrow_mut() += 1;
        let mut dns = self.dns.lock().unwrap();
        let answers = dns.get_mut(host).ok_or(TransportError::Dns)?;
        // Successive lookups pop a scripted answer; the last one repeats.
        Ok(if answers.len() > 1 {
            vec![answers.remove(0)]
        } else {
            answers.clone()
        })
    }

    fn get(&self, request: &Request<'_>) -> Result<Response, TransportError> {
        self.log.lock().unwrap().push(Logged {
            url: request.url.into(),
            addr: request.addr,
            range_start: request.range_start,
            if_range: request.if_range.map(str::to_owned),
        });
        let mut script = self.script.lock().unwrap();
        assert!(!script.is_empty(), "unexpected extra request");
        let step = script.remove(0)?;
        let body: Box<dyn Read + Send> = match step.break_after {
            Some(limit) => Box::new(Broken(Cursor::new(step.body), limit)),
            None => Box::new(Cursor::new(step.body)),
        };
        Ok(Response {
            status: step.status,
            content_length: step.content_length,
            content_type: step.content_type,
            etag: step.etag,
            content_range: step.content_range,
            location: step.location,
            body,
        })
    }

    fn sleep(&self, _: Duration) {}
}

fn fake(script: Vec<Result<Scripted, TransportError>>) -> Fake {
    let fake = Fake {
        script: Mutex::new(script),
        ..Fake::default()
    };
    for host in ["downloads.fixture.test", "elsewhere.fixture.test"] {
        fake.dns
            .lock()
            .unwrap()
            .insert(host.into(), vec![PUBLIC.parse().unwrap()]);
    }
    fake
}

fn downloader(fake: Fake, dir: &Path) -> Downloader<Fake> {
    Downloader::new(
        fake,
        &root(),
        dir,
        DownloadPolicy {
            backoff: Duration::ZERO,
            ..DownloadPolicy::default()
        },
    )
}

fn consent(rooted: &RootedCatalog) -> Consent {
    ConsentPrompt::for_package(rooted, ID, "1.0.0", NOW)
        .unwrap()
        .approve()
}

fn run(
    dl: &Downloader<Fake>,
    rooted: &RootedCatalog,
    cancel: &CancelToken,
) -> Result<Fetched, Error> {
    dl.download_package(rooted, ID, "1.0.0", NOW, &consent(rooted), cancel)
}

fn leftovers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(".part"))
                .collect()
        })
        .unwrap_or_default()
}

fn code(result: Result<Fetched, Error>) -> ErrorCode {
    result.expect_err("expected rejection").code
}

#[test]
fn consent_prompt_shows_origin_size_author_license_features_trust_and_disclosure() {
    let rooted = good_rooted();
    let prompt = ConsentPrompt::for_package(&rooted, ID, "1.0.0", NOW).unwrap();
    assert_eq!(prompt.origin, ORIGIN);
    assert_eq!(prompt.size, package_bytes().len() as u64);
    assert_eq!(prompt.authors, ["Fixture Author"]);
    assert_eq!(prompt.license, "CC0-1.0");
    assert_eq!(prompt.features_required, ["scene-v1"]);
    assert_eq!(prompt.trust_key_id, "catalog-1");
    assert!(prompt.disclosure.contains("connection metadata"));
    assert!(prompt.disclosure.contains("no installed-library inventory"));
}

#[test]
fn no_request_without_matching_consent_and_stale_metadata_is_refused() {
    let rooted = good_rooted();
    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(fake(vec![]), dir.path());
    // Consent for the preview does not authorize the package.
    let wrong = ConsentPrompt::for_preview(&rooted, ID, "1.0.0", NOW)
        .unwrap()
        .approve();
    let result = dl.download_package(&rooted, ID, "1.0.0", NOW, &wrong, &CancelToken::new());
    assert_eq!(code(result), ErrorCode::ConsentRequired);
    assert!(dl.transport().log.lock().unwrap().is_empty());
    assert_eq!(*dl.transport().resolves.borrow(), 0);
    assert_eq!(
        ConsentPrompt::for_package(&rooted, ID, "1.0.0", T0 + 30 * DAY)
            .unwrap_err()
            .code,
        ErrorCode::MetadataNotFresh
    );
}

#[test]
fn successful_download_verifies_hash_size_and_caches_atomically() {
    let rooted = good_rooted();
    let bytes = package_bytes();
    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(fake(vec![Ok(Scripted::ok(&bytes))]), dir.path());
    let fetched = run(&dl, &rooted, &CancelToken::new()).unwrap();
    assert_eq!(std::fs::read(&fetched.path).unwrap(), bytes);
    assert_eq!(fetched.record.origin, ORIGIN);
    assert_eq!(fetched.record.trust_key_id, "catalog-1");
    assert!(leftovers(dir.path()).is_empty());
    let log = dl.transport().log.lock().unwrap().clone();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].url, package_url());
    assert_eq!(
        log[0].addr,
        PUBLIC.parse::<IpAddr>().unwrap(),
        "connects to the validated address"
    );
    // The request carries only URL, address and resume validators.
    let text = format!("{log:?}");
    assert!(!text.contains(&dir.path().to_string_lossy().into_owned()));
    // A finalized cache hit needs zero further requests.
    let again = run(&dl, &rooted, &CancelToken::new()).unwrap();
    assert_eq!(again.path, fetched.path);
    assert_eq!(dl.transport().log.lock().unwrap().len(), 1);
}

#[test]
fn redirect_to_unapproved_origin_is_rejected_before_any_request_to_it() {
    let rooted = good_rooted();
    let dir = tempfile::tempdir().unwrap();
    let target = format!("{OTHER}/x.asciiwall");
    let dl = downloader(fake(vec![Ok(Scripted::redirect(&target))]), dir.path());
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::UnauthorizedOrigin
    );
    let log = dl.transport().log.lock().unwrap().clone();
    assert_eq!(log.len(), 1, "no request reached the unapproved origin");
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn redirects_with_userinfo_relative_junk_and_loops_are_rejected() {
    let rooted = good_rooted();
    for location in [
        "https://user:pw@downloads.fixture.test/x".to_string(),
        "http://downloads.fixture.test/x".to_string(),
        "file:///c:/secret".to_string(),
        "//evil.test/x".to_string(),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let dl = downloader(fake(vec![Ok(Scripted::redirect(&location))]), dir.path());
        let error = run(&dl, &rooted, &CancelToken::new()).unwrap_err();
        assert!(
            matches!(
                error.code,
                ErrorCode::UnauthorizedOrigin | ErrorCode::RedirectRejected
            ),
            "{location}: {:?}",
            error.code
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let hops = (0..10)
        .map(|_| Ok(Scripted::redirect("/loop")))
        .collect::<Vec<_>>();
    let dl = downloader(fake(hops), dir.path());
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::RedirectRejected
    );
    assert!(dl.transport().log.lock().unwrap().len() <= 4);
}

#[test]
fn approved_same_origin_redirect_is_followed() {
    let rooted = good_rooted();
    let bytes = package_bytes();
    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(
        fake(vec![
            Ok(Scripted::redirect("/mirror/aurora.asciiwall")),
            Ok(Scripted::ok(&bytes)),
        ]),
        dir.path(),
    );
    run(&dl, &rooted, &CancelToken::new()).unwrap();
    let log = dl.transport().log.lock().unwrap().clone();
    assert_eq!(log[1].url, format!("{ORIGIN}/mirror/aurora.asciiwall"));
}

#[test]
fn private_loopback_link_local_and_v6_targets_are_rejected() {
    let rooted = good_rooted();
    for address in [
        "127.0.0.1",
        "10.0.0.8",
        "172.16.5.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "::1",
        "fd00::1",
        "fe80::1",
        "::ffff:10.0.0.1",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let fake = fake(vec![]);
        fake.dns.lock().unwrap().insert(
            "downloads.fixture.test".into(),
            vec![address.parse().unwrap()],
        );
        let dl = downloader(fake, dir.path());
        assert_eq!(
            code(run(&dl, &rooted, &CancelToken::new())),
            ErrorCode::PrivateAddress,
            "{address}"
        );
        assert!(dl.transport().log.lock().unwrap().is_empty());
    }
}

#[test]
fn dns_answer_switching_to_private_between_hops_is_caught() {
    let rooted = good_rooted();
    let dir = tempfile::tempdir().unwrap();
    let fake = fake(vec![Ok(Scripted::redirect("/second"))]);
    fake.dns.lock().unwrap().insert(
        "downloads.fixture.test".into(),
        vec![PUBLIC.parse().unwrap(), "127.0.0.1".parse().unwrap()],
    );
    let dl = downloader(fake, dir.path());
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::PrivateAddress
    );
    // First hop went to the public address; the second never left.
    assert_eq!(dl.transport().log.lock().unwrap().len(), 1);
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn tls_failure_is_fatal_not_retried_and_leaves_nothing() {
    let rooted = good_rooted();
    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(fake(vec![Err(TransportError::Tls)]), dir.path());
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::TlsFailure
    );
    assert_eq!(dl.transport().log.lock().unwrap().len(), 1);
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn oversized_chunked_response_stops_at_the_cap_and_rejects() {
    let rooted = good_rooted();
    let mut body = package_bytes();
    body.extend(vec![0u8; 100_000]);
    let dir = tempfile::tempdir().unwrap();
    let mut scripted = Scripted::ok(&body);
    scripted.content_length = None; // chunked
    let dl = downloader(fake(vec![Ok(scripted)]), dir.path());
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::ResponseTooLarge
    );
    assert!(leftovers(dir.path()).is_empty());
    assert!(
        std::fs::read_dir(dir.path()).unwrap().next().is_none(),
        "nothing finalized"
    );
}

#[test]
fn lying_content_length_is_rejected_before_reading() {
    let rooted = good_rooted();
    let bytes = package_bytes();
    let dir = tempfile::tempdir().unwrap();
    let mut scripted = Scripted::ok(&bytes);
    scripted.content_length = Some(bytes.len() as u64 + 1);
    let dl = downloader(fake(vec![Ok(scripted)]), dir.path());
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::SizeMismatch
    );
}

#[test]
fn html_masquerading_as_package_is_rejected_by_type_and_by_hash() {
    let rooted = good_rooted();
    let html = b"<html>captive portal</html>";
    let dir = tempfile::tempdir().unwrap();
    let mut typed = Scripted::ok(html);
    typed.content_type = Some("text/html; charset=utf-8".into());
    let dl = downloader(fake(vec![Ok(typed)]), dir.path());
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::ContentTypeRejected
    );
    // Same-size HTML labeled as a binary still fails the whole-file hash.
    let mut padded = html.to_vec();
    padded.resize(package_bytes().len(), b' ');
    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(fake(vec![Ok(Scripted::ok(&padded))]), dir.path());
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::HashMismatch
    );
    assert!(leftovers(dir.path()).is_empty());
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[test]
fn digest_mismatch_never_finalizes_a_file() {
    let bytes = package_bytes();
    let rooted = rooted(bytes.len() as u64, &hex(b"something else"), 7);
    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(fake(vec![Ok(Scripted::ok(&bytes))]), dir.path());
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::HashMismatch
    );
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[test]
fn retries_are_finite_and_rate_limiting_leaves_no_partial_state() {
    let rooted = good_rooted();
    let dir = tempfile::tempdir().unwrap();
    let busy = || {
        Ok(Scripted {
            status: 429,
            ..Scripted::ok(b"")
        })
    };
    let dl = downloader(fake(vec![busy(), busy(), busy()]), dir.path());
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::HttpStatus
    );
    assert_eq!(
        dl.transport().log.lock().unwrap().len(),
        3,
        "3 attempts max"
    );
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[test]
fn interrupted_download_resumes_with_validated_range_and_etag() {
    let rooted = good_rooted();
    let bytes = package_bytes();
    let total = bytes.len() as u64;
    let dir = tempfile::tempdir().unwrap();
    let mut first = Scripted::ok(&bytes);
    first.break_after = Some(2000);
    let rest = Scripted {
        status: 206,
        content_length: Some(total - 2000),
        content_range: Some((2000, total - 1, Some(total))),
        ..Scripted::ok(&bytes[2000..])
    };
    let dl = downloader(fake(vec![Ok(first), Ok(rest)]), dir.path());
    let fetched = run(&dl, &rooted, &CancelToken::new()).unwrap();
    assert_eq!(std::fs::read(&fetched.path).unwrap(), bytes);
    let log = dl.transport().log.lock().unwrap().clone();
    assert_eq!(log[1].range_start, Some(2000));
    assert_eq!(log[1].if_range.as_deref(), Some("\"v1\""));
}

#[test]
fn stale_etag_or_wrong_range_restarts_from_zero_and_still_verifies() {
    let rooted = good_rooted();
    let bytes = package_bytes();
    let total = bytes.len() as u64;
    for bad in [
        // ETag changed: resource is different.
        Scripted {
            status: 206,
            etag: Some("\"v2\"".into()),
            content_length: Some(total - 2000),
            content_range: Some((2000, total - 1, Some(total))),
            ..Scripted::ok(&bytes[2000..])
        },
        // Server answers a different range than requested.
        Scripted {
            status: 206,
            content_length: Some(total - 1000),
            content_range: Some((1000, total - 1, Some(total))),
            ..Scripted::ok(&bytes[1000..])
        },
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Scripted::ok(&bytes);
        first.break_after = Some(2000);
        let dl = downloader(
            fake(vec![Ok(first), Ok(bad), Ok(Scripted::ok(&bytes))]),
            dir.path(),
        );
        let fetched = run(&dl, &rooted, &CancelToken::new()).unwrap();
        assert_eq!(std::fs::read(&fetched.path).unwrap(), bytes);
        assert_eq!(dl.transport().log.lock().unwrap().len(), 3);
    }
}

#[test]
fn resume_without_etag_restarts_instead_of_ranging() {
    let rooted = good_rooted();
    let bytes = package_bytes();
    let dir = tempfile::tempdir().unwrap();
    let mut first = Scripted::ok(&bytes);
    first.etag = None;
    first.break_after = Some(2000);
    let dl = downloader(fake(vec![Ok(first), Ok(Scripted::ok(&bytes))]), dir.path());
    run(&dl, &rooted, &CancelToken::new()).unwrap();
    assert_eq!(dl.transport().log.lock().unwrap()[1].range_start, None);
}

#[test]
fn cancel_removes_incomplete_data_and_never_touches_installed_packages() {
    let rooted = good_rooted();
    let bytes = package_bytes();
    let dir = tempfile::tempdir().unwrap();
    let installed = dir.path().join("installed-package");
    std::fs::write(&installed, b"installed").unwrap();
    let cancel = CancelToken::new();
    cancel.cancel();
    let dl = downloader(fake(vec![Ok(Scripted::ok(&bytes))]), dir.path());
    assert_eq!(code(run(&dl, &rooted, &cancel)), ErrorCode::Cancelled);
    assert!(leftovers(dir.path()).is_empty());
    assert_eq!(std::fs::read(&installed).unwrap(), b"installed");
    assert!(dl.transport().log.lock().unwrap().is_empty());
}

#[test]
fn declared_sizes_beyond_budgets_are_refused_without_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let huge = rooted(MAX_REMOTE_SIZE, &hex(b"x"), 7);
    let dl = downloader(fake(vec![]), dir.path());
    // Package at the 1 GiB schema ceiling is allowed by policy; one above the
    // downloader's configured cap is not.
    let small = Downloader::new(
        fake(vec![]),
        &root(),
        dir.path(),
        DownloadPolicy {
            max_package_bytes: 1024,
            ..DownloadPolicy::default()
        },
    );
    assert_eq!(
        code(small.download_package(
            &huge,
            ID,
            "1.0.0",
            NOW,
            &consent(&huge),
            &CancelToken::new()
        )),
        ErrorCode::ResponseTooLarge
    );
    assert!(small.transport().log.lock().unwrap().is_empty());
    drop(dl);
    // A preview over 8 MiB is refused.
    let big_preview = rooted(10, &hex(b"x"), MAX_PREVIEW_BYTES + 1);
    let consent = ConsentPrompt::for_preview(&big_preview, ID, "1.0.0", NOW)
        .unwrap()
        .approve();
    let dl = downloader(fake(vec![]), dir.path());
    assert_eq!(
        dl.download_preview(
            &big_preview,
            ID,
            "1.0.0",
            NOW,
            &consent,
            &CancelToken::new()
        )
        .unwrap_err()
        .code,
        ErrorCode::ResponseTooLarge
    );
}

#[test]
fn preview_download_is_separate_consent_and_bounded() {
    let rooted = good_rooted();
    let dir = tempfile::tempdir().unwrap();
    let consent = ConsentPrompt::for_preview(&rooted, ID, "1.0.0", NOW)
        .unwrap()
        .approve();
    let dl = downloader(fake(vec![Ok(Scripted::ok(&preview_bytes()))]), dir.path());
    let fetched = dl
        .download_preview(&rooted, ID, "1.0.0", NOW, &consent, &CancelToken::new())
        .unwrap();
    assert_eq!(std::fs::read(&fetched.path).unwrap(), preview_bytes());
    assert_eq!(
        fetched.preview,
        Some(PreviewImage {
            format: PreviewFormat::Png,
            width: 64,
            height: 36
        })
    );
    assert_eq!(
        dl.transport().log.lock().unwrap()[0].url,
        preview_url(),
        "only the approved preview URL was requested"
    );
}

#[test]
fn catalog_refresh_is_bounded_to_16_mib_and_needs_consent() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("{ORIGIN}/catalog.json");
    let consent = ConsentPrompt::for_catalog(&url).unwrap().approve();
    let mut oversized = Scripted::ok(&[]);
    oversized.content_length = None;
    oversized.body = vec![b'{'; 16 * 1024 * 1024 + 1];
    let dl = downloader(fake(vec![Ok(oversized)]), dir.path());
    assert_eq!(
        dl.fetch_catalog_bytes(&url, &consent, &CancelToken::new())
            .unwrap_err()
            .code,
        ErrorCode::ResponseTooLarge
    );
    let dl = downloader(fake(vec![Ok(Scripted::ok(b"{}"))]), dir.path());
    assert_eq!(
        dl.fetch_catalog_bytes(&url, &consent, &CancelToken::new())
            .unwrap(),
        b"{}"
    );
    // A consent for another URL does not authorize this one.
    let other = ConsentPrompt::for_catalog(&format!("{ORIGIN}/other.json"))
        .unwrap()
        .approve();
    assert_eq!(
        dl.fetch_catalog_bytes(&url, &other, &CancelToken::new())
            .unwrap_err()
            .code,
        ErrorCode::ConsentRequired
    );
}

#[test]
fn network_failure_does_not_change_active_pin_or_trust_state() {
    let rooted = good_rooted();
    let before = rooted.clone();
    let mut state = CatalogTrustState::new();
    state.commit(&rooted);
    let snapshot = state.clone();
    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(
        fake((0..3).map(|_| Err(TransportError::Connection)).collect()),
        dir.path(),
    );
    assert_eq!(
        code(run(&dl, &rooted, &CancelToken::new())),
        ErrorCode::NetworkFailure
    );
    assert_eq!(state, snapshot);
    assert_eq!(rooted, before);
}

#[test]
fn preview_over_the_decoded_image_budget_or_not_an_image_is_rejected_and_not_cached() {
    let cases: Vec<(&str, Vec<u8>, u64)> = vec![
        (
            "html",
            b"<!doctype html><html>captive portal</html>".to_vec(),
            u64::MAX,
        ),
        ("huge-png", png_preview(8192, 8192), u64::MAX),
        (
            "long-side",
            png_preview(MAX_PREVIEW_DIMENSION + 1, 1),
            u64::MAX,
        ),
        ("zero", png_preview(0, 10), u64::MAX),
        ("policy", png_preview(64, 36), 64 * 35),
    ];
    for (name, body, budget) in cases {
        let dir = tempfile::tempdir().unwrap();
        let rooted = rooted_with_preview(
            package_bytes().len() as u64,
            &hex(&package_bytes()),
            &hex(&body),
            body.len() as u64,
        );
        let consent = ConsentPrompt::for_preview(&rooted, ID, "1.0.0", NOW)
            .unwrap()
            .approve();
        let cache = dir.path().join("cache");
        let dl = Downloader::new(
            fake(vec![Ok(Scripted::ok(&body))]),
            &root(),
            &cache,
            DownloadPolicy {
                backoff: Duration::ZERO,
                max_preview_decoded_pixels: budget,
                ..DownloadPolicy::default()
            },
        );
        let error = dl
            .download_preview(&rooted, ID, "1.0.0", NOW, &consent, &CancelToken::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::PreviewRejected, "{name}");
        let left: Vec<_> = std::fs::read_dir(&cache).unwrap().collect();
        assert!(left.is_empty(), "{name}: rejected preview stayed cached");
    }
}

#[test]
fn preview_headers_are_read_without_decoding() {
    // Baseline JPEG: SOI, APP0, SOF0 (height 300, width 400), then SOS.
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x4a, 0x46];
    jpeg.extend_from_slice(&[0xff, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x01, 0x2c, 0x01, 0x90]);
    let image = inspect_preview(&jpeg, MAX_PREVIEW_DECODED_PIXELS).unwrap();
    assert_eq!(
        (image.format, image.width, image.height),
        (PreviewFormat::Jpeg, 400, 300)
    );
    assert_eq!(image.decoded_bytes(), 400 * 300 * 4);
    // Scan data before any frame header, truncation and DHT-only streams are rejected.
    for bad in [
        vec![0xff, 0xd8, 0xff, 0xda, 0x00, 0x02],
        vec![0xff, 0xd8, 0xff, 0xc0, 0x00],
        vec![0xff, 0xd8, 0xff, 0xc4, 0x00, 0x02, 0xff, 0xd9],
        vec![0xff, 0xd8, 0x00],
        png_preview(1, 1)[..20].to_vec(),
    ] {
        assert_eq!(
            inspect_preview(&bad, MAX_PREVIEW_DECODED_PIXELS)
                .unwrap_err()
                .code,
            ErrorCode::PreviewRejected,
            "{bad:02x?}"
        );
    }
    // The caller's budget never exceeds the built-in cap.
    assert!(inspect_preview(&png_preview(4096, 4096), u64::MAX).is_ok());
    assert!(inspect_preview(&png_preview(4097, 4096), u64::MAX).is_err());
}
