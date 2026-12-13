//! Optional catalog networking controller (cargo feature `catalog`, off by default).
//!
//! This module is the only place in the workspace that models outbound network requests, and it
//! is compiled only when the `catalog` feature is enabled, so a core build carries no catalog
//! request code. It contains no HTTP/TLS stack: a [`CatalogTransport`] supplied by the host
//! performs I/O, and the controller enforces policy around it:
//!
//! - activation requires a [`DisclosureAck`] that can only be produced from the user-facing
//!   [`CatalogDisclosure`] together with a [`UserAction`]; package data has no path to it;
//! - every request URL and every redirect target must be `https` on an approved origin, with at
//!   most [`MAX_REDIRECTS`] hops and no downgrade;
//! - transports must declare certificate validation; a transport that reports
//!   [`CertificateValidation::Disabled`] is refused before any request;
//! - request shape is fixed ([`CatalogRequest`]): only a catalog index refresh or a package/preview
//!   download by validated package identifier. There is no field that could carry library
//!   inventory, active wallpaper data, cursor events or local paths, and headers are constant;
//! - payloads, timeouts, attempts and cache size are bounded by validated [`CatalogLimits`], and a
//!   [`CancelFlag`] is checked before every attempt, hop and backoff wait;
//! - metadata links ([`MetadataLink`]) are display-only and produce an [`OpenLinkRequest`] only
//!   from a [`UserAction`]; nothing here fetches them.

use std::{
    collections::VecDeque,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// Maximum redirect hops followed for one request.
pub const MAX_REDIRECTS: u8 = 3;
/// Hard ceiling for configurable attempts per request (first try plus retries).
pub const MAX_ATTEMPTS_CEILING: u8 = 5;
/// Maximum number of approved origins in one policy.
pub const MAX_APPROVED_ORIGINS: usize = 8;
/// Maximum accepted URL length in bytes.
pub const MAX_URL_BYTES: usize = 2048;
/// Constant user agent; carries no version, machine or user identifier.
pub const USER_AGENT: &str = "AsciiWall-Catalog";

/// Typed catalog policy failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CatalogError {
    /// URL is malformed, too long, carries credentials/fragment/query or is not `https`.
    InvalidUrl(&'static str),
    /// URL origin is not on the approved list.
    OriginNotApproved,
    /// Policy construction failed (empty, duplicate or too many origins).
    InvalidPolicy(&'static str),
    /// Limits are zero or above their hard ceilings.
    InvalidLimits(&'static str),
    /// Package identifier is not a plain catalog identifier.
    InvalidPackageId,
    /// Transport does not validate server certificates.
    CertificateValidationRequired,
    /// Redirect chain exceeded [`MAX_REDIRECTS`].
    TooManyRedirects,
    /// Redirect target is not an approved `https` origin.
    RedirectRefused,
    /// Response body exceeded the configured limit.
    PayloadTooLarge,
    /// Server returned a non-success status that is not retried.
    HttpStatus(u16),
    /// All permitted attempts failed with retryable errors.
    RetriesExhausted,
    /// The user cancelled.
    Cancelled,
    /// Transport-level failure that is not retried (for example TLS).
    Transport(TransportFailure),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(reason) => write!(f, "invalid catalog URL: {reason}"),
            Self::OriginNotApproved => f.write_str("catalog origin is not approved"),
            Self::InvalidPolicy(reason) => write!(f, "invalid catalog policy: {reason}"),
            Self::InvalidLimits(reason) => write!(f, "invalid catalog limits: {reason}"),
            Self::InvalidPackageId => f.write_str("invalid catalog package identifier"),
            Self::CertificateValidationRequired => {
                f.write_str("catalog transport must validate certificates")
            }
            Self::TooManyRedirects => f.write_str("too many catalog redirects"),
            Self::RedirectRefused => f.write_str("catalog redirect refused"),
            Self::PayloadTooLarge => f.write_str("catalog payload too large"),
            Self::HttpStatus(status) => write!(f, "catalog HTTP status {status}"),
            Self::RetriesExhausted => f.write_str("catalog retries exhausted"),
            Self::Cancelled => f.write_str("catalog request cancelled"),
            Self::Transport(failure) => write!(f, "catalog transport failure: {failure:?}"),
        }
    }
}

impl std::error::Error for CatalogError {}

/// Evidence that a user interface event (click, key press) initiated an action.
///
/// The host UI constructs this only in its input handlers. Package, scene and settings data never
/// produce one; no deserializer or conversion exists.
#[derive(Debug)]
pub struct UserAction(());

impl UserAction {
    /// Called by the host UI in a direct response to a user input event.
    pub fn from_ui_input() -> Self {
        Self(())
    }
}

/// An `https` origin approved for catalog traffic.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovedOrigin {
    host: String,
    port: u16,
}

impl ApprovedOrigin {
    /// Parses `https://host[:port]` with no path other than `/`.
    pub fn parse(origin: &str) -> Result<Self, CatalogError> {
        let url = CatalogUrl::parse(origin)?;
        if url.path != "/" {
            return Err(CatalogError::InvalidUrl("origin must not contain a path"));
        }
        Ok(url.origin)
    }

    /// Lowercase DNS host name.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// TCP port (443 unless explicit).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Canonical `https://host[:port]` text.
    pub fn to_origin_string(&self) -> String {
        if self.port == 443 {
            format!("https://{}", self.host)
        } else {
            format!("https://{}:{}", self.host, self.port)
        }
    }
}

/// A validated absolute `https` URL without credentials, query or fragment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogUrl {
    origin: ApprovedOrigin,
    path: String,
}

impl CatalogUrl {
    /// Parses and validates an absolute `https` URL.
    pub fn parse(text: &str) -> Result<Self, CatalogError> {
        if text.len() > MAX_URL_BYTES {
            return Err(CatalogError::InvalidUrl("URL too long"));
        }
        if text.bytes().any(|b| !(0x21..0x7f).contains(&b)) {
            return Err(CatalogError::InvalidUrl(
                "URL contains whitespace or non-ASCII",
            ));
        }
        let Some((scheme, rest)) = text.split_once("://") else {
            return Err(CatalogError::InvalidUrl("URL must be absolute"));
        };
        if !scheme.eq_ignore_ascii_case("https") {
            return Err(CatalogError::InvalidUrl("only https is permitted"));
        }
        if rest.contains('#') {
            return Err(CatalogError::InvalidUrl("fragments are not permitted"));
        }
        if rest.contains('?') {
            return Err(CatalogError::InvalidUrl("query strings are not permitted"));
        }
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        if authority.contains('@') {
            return Err(CatalogError::InvalidUrl("credentials are not permitted"));
        }
        if path.contains('\\') || path.split('/').any(|segment| segment == "..") {
            return Err(CatalogError::InvalidUrl("path traversal is not permitted"));
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => {
                let port = port
                    .parse::<u16>()
                    .ok()
                    .filter(|port| *port != 0)
                    .ok_or(CatalogError::InvalidUrl("invalid port"))?;
                (host, port)
            }
            None => (authority, 443),
        };
        let host = host.to_ascii_lowercase();
        if !is_dns_host(&host) {
            return Err(CatalogError::InvalidUrl("host must be a public DNS name"));
        }
        Ok(Self {
            origin: ApprovedOrigin { host, port },
            path: path.to_owned(),
        })
    }

    /// Origin of this URL.
    pub fn origin(&self) -> &ApprovedOrigin {
        &self.origin
    }

    /// Absolute path, beginning with `/`.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Canonical URL text.
    pub fn as_string(&self) -> String {
        format!("{}{}", self.origin.to_origin_string(), self.path)
    }
}

fn is_dns_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host == "localhost" || host.ends_with(".localhost") {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    // Require a dotted name and refuse IP literals (all-numeric final label).
    if labels.len() < 2
        || labels
            .last()
            .is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

/// Bounded catalog request limits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CatalogLimits {
    /// Maximum catalog index body.
    pub max_index_bytes: u64,
    /// Maximum package or preview body.
    pub max_download_bytes: u64,
    /// Connection establishment timeout.
    pub connect_timeout: Duration,
    /// Whole-request deadline per attempt.
    pub request_timeout: Duration,
    /// Attempts per request including the first try.
    pub max_attempts: u8,
    /// Delay before the first retry; doubles per retry up to `max_backoff`.
    pub initial_backoff: Duration,
    /// Ceiling for a single backoff wait.
    pub max_backoff: Duration,
    /// Maximum cached responses.
    pub max_cache_entries: usize,
    /// Maximum cached bytes.
    pub max_cache_bytes: u64,
}

impl Default for CatalogLimits {
    fn default() -> Self {
        Self {
            max_index_bytes: 4 * 1024 * 1024,
            max_download_bytes: 256 * 1024 * 1024,
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(60),
            max_attempts: 3,
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(8),
            max_cache_entries: 64,
            max_cache_bytes: 16 * 1024 * 1024,
        }
    }
}

impl CatalogLimits {
    /// Rejects zero values and values above hard ceilings.
    pub fn validate(&self) -> Result<(), CatalogError> {
        if self.max_index_bytes == 0 || self.max_index_bytes > 64 * 1024 * 1024 {
            return Err(CatalogError::InvalidLimits("index size"));
        }
        if self.max_download_bytes == 0 || self.max_download_bytes > 2 * 1024 * 1024 * 1024 {
            return Err(CatalogError::InvalidLimits("download size"));
        }
        if self.connect_timeout.is_zero() || self.connect_timeout > Duration::from_secs(60) {
            return Err(CatalogError::InvalidLimits("connect timeout"));
        }
        if self.request_timeout.is_zero() || self.request_timeout > Duration::from_secs(600) {
            return Err(CatalogError::InvalidLimits("request timeout"));
        }
        if self.max_attempts == 0 || self.max_attempts > MAX_ATTEMPTS_CEILING {
            return Err(CatalogError::InvalidLimits("attempts"));
        }
        if self.max_backoff > Duration::from_secs(60) || self.initial_backoff > self.max_backoff {
            return Err(CatalogError::InvalidLimits("backoff"));
        }
        if self.max_cache_entries > 1024 || self.max_cache_bytes > 256 * 1024 * 1024 {
            return Err(CatalogError::InvalidLimits("cache"));
        }
        Ok(())
    }

    /// Backoff before retry number `retry` (1-based), capped at `max_backoff`.
    pub fn backoff(&self, retry: u8) -> Duration {
        let factor = 1u32 << u32::from(retry.saturating_sub(1)).min(16);
        self.initial_backoff
            .checked_mul(factor)
            .unwrap_or(self.max_backoff)
            .min(self.max_backoff)
    }
}

/// Approved origins plus limits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogPolicy {
    origins: Vec<ApprovedOrigin>,
    limits: CatalogLimits,
}

impl CatalogPolicy {
    /// Builds a policy from 1..=[`MAX_APPROVED_ORIGINS`] distinct origins.
    pub fn new(origins: Vec<ApprovedOrigin>, limits: CatalogLimits) -> Result<Self, CatalogError> {
        if origins.is_empty() {
            return Err(CatalogError::InvalidPolicy("no approved origin"));
        }
        if origins.len() > MAX_APPROVED_ORIGINS {
            return Err(CatalogError::InvalidPolicy("too many origins"));
        }
        for (index, origin) in origins.iter().enumerate() {
            if origins[..index].contains(origin) {
                return Err(CatalogError::InvalidPolicy("duplicate origin"));
            }
        }
        limits.validate()?;
        Ok(Self { origins, limits })
    }

    /// Approved origins; the first is the catalog origin for requests.
    pub fn origins(&self) -> &[ApprovedOrigin] {
        &self.origins
    }

    /// Request limits.
    pub fn limits(&self) -> &CatalogLimits {
        &self.limits
    }

    /// Checks that a URL targets an approved origin.
    pub fn check_url(&self, url: &CatalogUrl) -> Result<(), CatalogError> {
        if self.origins.contains(&url.origin) {
            Ok(())
        } else {
            Err(CatalogError::OriginNotApproved)
        }
    }

    /// Validates redirect hop `hop` (1-based) to `location`.
    ///
    /// Relative locations (`/path`) stay on the current origin; absolute ones must be `https` on an
    /// approved origin.
    pub fn check_redirect(
        &self,
        from: &CatalogUrl,
        location: &str,
        hop: u8,
    ) -> Result<CatalogUrl, CatalogError> {
        if hop > MAX_REDIRECTS {
            return Err(CatalogError::TooManyRedirects);
        }
        let target = if location.starts_with('/') && !location.starts_with("//") {
            CatalogUrl::parse(&format!("{}{location}", from.origin.to_origin_string()))
        } else {
            CatalogUrl::parse(location)
        }
        .map_err(|_| CatalogError::RedirectRefused)?;
        self.check_url(&target)
            .map_err(|_| CatalogError::RedirectRefused)?;
        Ok(target)
    }

    /// The text shown before the user enables catalog access.
    pub fn disclosure(&self) -> CatalogDisclosure {
        CatalogDisclosure {
            destinations: self
                .origins
                .iter()
                .map(ApprovedOrigin::to_origin_string)
                .collect(),
        }
    }
}

/// What enabling catalog access reveals, shown before activation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogDisclosure {
    destinations: Vec<String>,
}

/// Information the destination host necessarily observes.
pub const DISCLOSED_CONNECTION_METADATA: [&str; 5] = [
    "your public IP address and approximate network location",
    "the time and size of each request",
    "the requested catalog path or package identifier",
    "TLS connection details such as the server name",
    "the constant user agent \"AsciiWall-Catalog\"",
];

/// Information AsciiWall never sends to a catalog host.
pub const NEVER_SENT: [&str; 6] = [
    "installed library inventory",
    "active wallpaper or scene details",
    "cursor or input events",
    "local file paths or user names",
    "machine or account identifiers",
    "settings or diagnostics",
];

/// Statement of limits on what the application can promise.
pub const INDEPENDENT_TELEMETRY_LIMIT: &str = "AsciiWall has no built-in telemetry. It cannot \
control independent logging by the catalog host, the operating system, GPU drivers or network \
providers.";

impl CatalogDisclosure {
    /// Destination origins.
    pub fn destinations(&self) -> &[String] {
        &self.destinations
    }

    /// Connection metadata the host observes.
    pub fn reveals(&self) -> &'static [&'static str] {
        &DISCLOSED_CONNECTION_METADATA
    }

    /// Data that is never sent.
    pub fn never_sent(&self) -> &'static [&'static str] {
        &NEVER_SENT
    }

    /// Plain-text rendering for the consent dialog.
    pub fn render(&self) -> String {
        let mut text = String::from("Catalog access connects to:\n");
        for destination in &self.destinations {
            text.push_str("  ");
            text.push_str(destination);
            text.push('\n');
        }
        text.push_str("That host can observe:\n");
        for item in DISCLOSED_CONNECTION_METADATA {
            text.push_str("  - ");
            text.push_str(item);
            text.push('\n');
        }
        text.push_str("AsciiWall never sends:\n");
        for item in NEVER_SENT {
            text.push_str("  - ");
            text.push_str(item);
            text.push('\n');
        }
        text.push_str(INDEPENDENT_TELEMETRY_LIMIT);
        text
    }

    /// Records that the user read this disclosure and chose to enable catalog access.
    pub fn acknowledge(&self, _action: UserAction) -> DisclosureAck {
        DisclosureAck {
            destinations: self.destinations.clone(),
        }
    }
}

/// Proof that the user enabled catalog access after seeing the disclosure.
#[derive(Debug)]
pub struct DisclosureAck {
    destinations: Vec<String>,
}

impl DisclosureAck {
    fn covers(&self, policy: &CatalogPolicy) -> bool {
        policy
            .origins
            .iter()
            .all(|origin| self.destinations.contains(&origin.to_origin_string()))
    }
}

/// Validated catalog package identifier (`[a-z0-9][a-z0-9._-]{0,63}`, no `..`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageId(String);

impl PackageId {
    /// Parses an identifier; paths, separators and uppercase are refused.
    pub fn parse(text: &str) -> Result<Self, CatalogError> {
        let bytes = text.as_bytes();
        let valid = !bytes.is_empty()
            && bytes.len() <= 64
            && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
            && bytes.iter().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
            })
            && !text.contains("..");
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(CatalogError::InvalidPackageId)
        }
    }

    /// Identifier text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The only request kinds the controller issues.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CatalogRequest {
    /// Manual catalog index refresh.
    RefreshIndex,
    /// Approved package download.
    DownloadPackage(PackageId),
    /// Approved preview download.
    DownloadPreview(PackageId),
}

impl CatalogRequest {
    fn path(&self) -> String {
        match self {
            Self::RefreshIndex => "/v1/index.json".to_owned(),
            Self::DownloadPackage(id) => format!("/v1/packages/{}.asciiwall", id.as_str()),
            Self::DownloadPreview(id) => format!("/v1/previews/{}.png", id.as_str()),
        }
    }
}

/// Fixed request headers. No cookies, authorization, identifiers or locale.
pub const REQUEST_HEADERS: [(&str, &str); 3] = [
    (
        "Accept",
        "application/json, application/octet-stream, image/png",
    ),
    ("User-Agent", USER_AGENT),
    ("Cache-Control", "no-cache"),
];

/// Request handed to a transport. Always `GET`, always the fixed headers, never a body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransportRequest {
    /// Target URL (approved origin, `https`).
    pub url: CatalogUrl,
    /// Transport must stop reading and fail once the body exceeds this.
    pub max_body_bytes: u64,
    /// Connection timeout.
    pub connect_timeout: Duration,
    /// Whole-attempt timeout.
    pub request_timeout: Duration,
}

impl TransportRequest {
    /// Constant headers.
    pub fn headers(&self) -> &'static [(&'static str, &'static str)] {
        &REQUEST_HEADERS
    }
}

/// Transport certificate posture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CertificateValidation {
    /// Validates chains against the platform trust store and checks the host name.
    PlatformRoots,
    /// Validates against bundled roots and checks the host name.
    BundledRoots,
    /// Does not validate; always refused.
    Disabled,
}

/// Transport outcome for one hop.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TransportResponse {
    /// Final response with status and body.
    Body {
        /// HTTP status.
        status: u16,
        /// Response body.
        bytes: Vec<u8>,
    },
    /// Redirect (3xx) with the raw `Location` header; never followed by the transport itself.
    Redirect {
        /// Raw location value.
        location: String,
    },
}

/// Transport failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportFailure {
    /// Connection could not be established (retryable).
    Connect,
    /// Attempt deadline elapsed (retryable).
    Timeout,
    /// TLS handshake or certificate failure (not retryable).
    Tls,
    /// Body exceeded `max_body_bytes`.
    BodyTooLarge,
    /// Transport observed cancellation.
    Cancelled,
}

/// Shared cancellation flag for the UI Cancel action.
#[derive(Clone, Debug, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    /// New, not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Whether cancellation was requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Host-provided HTTPS transport. It must not follow redirects, add headers or retry itself.
pub trait CatalogTransport {
    /// Certificate validation the transport performs.
    fn certificate_validation(&self) -> CertificateValidation;

    /// Performs one `GET` hop.
    fn send(
        &mut self,
        request: &TransportRequest,
        cancel: &CancelFlag,
    ) -> Result<TransportResponse, TransportFailure>;

    /// Waits before a retry; must return early when cancelled.
    fn wait(&mut self, delay: Duration, cancel: &CancelFlag) {
        let step = Duration::from_millis(50);
        let mut remaining = delay;
        while !remaining.is_zero() && !cancel.is_cancelled() {
            let slice = remaining.min(step);
            std::thread::sleep(slice);
            remaining -= slice;
        }
    }
}

/// Bounded in-memory response cache (oldest evicted first).
#[derive(Debug, Default)]
pub struct CatalogCache {
    entries: VecDeque<(String, Vec<u8>)>,
    bytes: u64,
}

impl CatalogCache {
    /// Cached body for a URL.
    pub fn get(&self, url: &CatalogUrl) -> Option<&[u8]> {
        let key = url.as_string();
        self.entries
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_slice())
    }

    /// Number of cached entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total cached bytes.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Removes every cached entry.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    fn insert(&mut self, url: &CatalogUrl, body: &[u8], limits: &CatalogLimits) {
        let size = body.len() as u64;
        if limits.max_cache_entries == 0 || size > limits.max_cache_bytes {
            return;
        }
        let key = url.as_string();
        if let Some(index) = self.entries.iter().position(|(k, _)| *k == key)
            && let Some((_, old)) = self.entries.remove(index)
        {
            self.bytes -= old.len() as u64;
        }
        while self.entries.len() >= limits.max_cache_entries
            || self.bytes + size > limits.max_cache_bytes
        {
            match self.entries.pop_front() {
                Some((_, old)) => self.bytes -= old.len() as u64,
                None => break,
            }
        }
        self.bytes += size;
        self.entries.push_back((key, body.to_vec()));
    }
}

/// Catalog controller enforcing policy around a transport.
pub struct CatalogClient<T: CatalogTransport> {
    policy: CatalogPolicy,
    transport: T,
    cache: CatalogCache,
}

impl<T: CatalogTransport> fmt::Debug for CatalogClient<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogClient")
            .field("policy", &self.policy)
            .field("cache_entries", &self.cache.len())
            .finish_non_exhaustive()
    }
}

impl<T: CatalogTransport> CatalogClient<T> {
    /// Enables catalog access. Requires an acknowledgement covering every approved origin and a
    /// certificate-validating transport.
    pub fn enable(
        policy: CatalogPolicy,
        ack: &DisclosureAck,
        transport: T,
    ) -> Result<Self, CatalogError> {
        if !ack.covers(&policy) {
            return Err(CatalogError::InvalidPolicy(
                "disclosure was not acknowledged for every origin",
            ));
        }
        if transport.certificate_validation() == CertificateValidation::Disabled {
            return Err(CatalogError::CertificateValidationRequired);
        }
        Ok(Self {
            policy,
            transport,
            cache: CatalogCache::default(),
        })
    }

    /// Policy in force.
    pub fn policy(&self) -> &CatalogPolicy {
        &self.policy
    }

    /// Response cache.
    pub fn cache(&self) -> &CatalogCache {
        &self.cache
    }

    /// Clears the response cache.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    /// Consumes the client, returning the transport.
    pub fn into_transport(self) -> T {
        self.transport
    }

    /// Performs one user-initiated request with bounded attempts, redirects and payload.
    pub fn fetch(
        &mut self,
        request: &CatalogRequest,
        _action: UserAction,
        cancel: &CancelFlag,
    ) -> Result<Vec<u8>, CatalogError> {
        let origin = &self.policy.origins[0];
        let url = CatalogUrl {
            origin: origin.clone(),
            path: request.path(),
        };
        self.policy.check_url(&url)?;
        let max_body_bytes = match request {
            CatalogRequest::RefreshIndex => self.policy.limits.max_index_bytes,
            _ => self.policy.limits.max_download_bytes,
        };
        let limits = self.policy.limits;
        let mut attempt: u8 = 0;
        loop {
            if cancel.is_cancelled() {
                return Err(CatalogError::Cancelled);
            }
            attempt += 1;
            match self.attempt(&url, max_body_bytes, cancel) {
                Ok(body) => {
                    if matches!(request, CatalogRequest::RefreshIndex) {
                        self.cache.insert(&url, &body, &limits);
                    }
                    return Ok(body);
                }
                Err(error) if is_retryable(&error) => {
                    if attempt >= limits.max_attempts {
                        return Err(CatalogError::RetriesExhausted);
                    }
                    self.transport.wait(limits.backoff(attempt), cancel);
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn attempt(
        &mut self,
        start: &CatalogUrl,
        max_body_bytes: u64,
        cancel: &CancelFlag,
    ) -> Result<Vec<u8>, CatalogError> {
        let mut url = start.clone();
        let mut hop: u8 = 0;
        loop {
            if cancel.is_cancelled() {
                return Err(CatalogError::Cancelled);
            }
            let request = TransportRequest {
                url: url.clone(),
                max_body_bytes,
                connect_timeout: self.policy.limits.connect_timeout,
                request_timeout: self.policy.limits.request_timeout,
            };
            match self.transport.send(&request, cancel) {
                Ok(TransportResponse::Body { status, bytes }) => {
                    if bytes.len() as u64 > max_body_bytes {
                        return Err(CatalogError::PayloadTooLarge);
                    }
                    return match status {
                        200..=299 => Ok(bytes),
                        _ => Err(CatalogError::HttpStatus(status)),
                    };
                }
                Ok(TransportResponse::Redirect { location }) => {
                    hop += 1;
                    url = self.policy.check_redirect(&url, &location, hop)?;
                }
                Err(TransportFailure::Cancelled) => return Err(CatalogError::Cancelled),
                Err(TransportFailure::BodyTooLarge) => return Err(CatalogError::PayloadTooLarge),
                Err(failure) => return Err(CatalogError::Transport(failure)),
            }
        }
    }
}

fn is_retryable(error: &CatalogError) -> bool {
    match error {
        CatalogError::Transport(TransportFailure::Connect | TransportFailure::Timeout) => true,
        CatalogError::HttpStatus(status) => matches!(status, 429 | 500..=599),
        _ => false,
    }
}

/// A metadata link from package data, shown as text and opened only by user action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetadataLink(CatalogUrl);

/// Request for the host to open a link in the user's browser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenLinkRequest {
    /// URL to open.
    pub url: String,
}

impl MetadataLink {
    /// Accepts `https` links without credentials; anything else is shown as plain text only.
    pub fn from_package_text(text: &str) -> Option<Self> {
        CatalogUrl::parse(text).ok().map(Self)
    }

    /// Display text.
    pub fn display(&self) -> String {
        self.0.as_string()
    }

    /// Opening a link requires a user action; nothing fetches it in the background.
    pub fn open(&self, _action: UserAction) -> OpenLinkRequest {
        OpenLinkRequest {
            url: self.0.as_string(),
        }
    }
}
