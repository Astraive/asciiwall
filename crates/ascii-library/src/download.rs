//! Optional, consent-gated catalog/package/preview downloader (LIBAPP-005).
//!
//! Compiled only with the `online-catalog` feature (off by default). Nothing
//! else in the library calls into it; packages, decoders and scenes have no way
//! to reach it. The downloader owns the network-to-temporary-file boundary
//! only: archive-to-installed-tree safety stays with the package importer, and
//! callers must still run that importer plus
//! [`CatalogEntry::check_manifest_agreement`] on a [`Fetched`] package.
//!
//! The HTTP/TLS client is deliberately not part of this crate: a [`Transport`]
//! performs one validated GET to a caller-resolved address with certificate
//! validation and reports typed failures. A transport cannot be told to skip
//! TLS or signature checks, and [`Request`] has no field that could carry
//! installed inventory, wallpaper state, cursor/window data or local paths.
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::catalog::{CatalogEntry, MAX_CATALOG_BYTES, MAX_REMOTE_SIZE, RemoteFile};
use crate::error::{Error, ErrorCode};
use crate::trust_root::{RootedCatalog, TrustRoot, origin_of};

/// Static preview transfer budget (8 MiB).
pub const MAX_PREVIEW_BYTES: u64 = 8 * 1024 * 1024;
/// Decoded-image budget for a static preview: 4096 x 4096 pixels (64 MiB as RGBA8).
pub const MAX_PREVIEW_DECODED_PIXELS: u64 = 4096 * 4096;
/// Longest side accepted for a static preview, independent of the pixel budget.
pub const MAX_PREVIEW_DIMENSION: u32 = 8192;
/// Text shown with the destination origin before online access is enabled.
pub const NETWORK_DISCLOSURE: &str = "Connecting to this HTTPS origin reveals ordinary connection metadata (your IP address, the time and the requested file) to its host and network operators. AsciiWall sends no installed-library inventory, active wallpaper details, cursor or window data, or local paths.";

/// What one approval screen shows before any request is made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConsentPrompt {
    pub origin: String,
    pub url: String,
    pub size: u64,
    pub authors: Vec<String>,
    pub license: String,
    pub features_required: Vec<String>,
    /// Key that signed the catalog entry (the displayed trust basis).
    pub trust_key_id: String,
    pub disclosure: &'static str,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Package,
    Preview,
    Catalog,
}

impl ConsentPrompt {
    /// Prompt for downloading an approved, fresh catalog package. Fails for
    /// stale metadata or an entry outside the signed catalog.
    pub fn for_package(
        rooted: &RootedCatalog,
        id: &str,
        version: &str,
        now_unix_seconds: i64,
    ) -> Result<Self, Error> {
        let entry = rooted.authorize_install(id, version, now_unix_seconds)?;
        Ok(Self::from_entry(
            rooted,
            entry,
            &entry.package,
            Kind::Package,
        ))
    }

    /// Prompt for fetching an entry's static preview (never automatic).
    pub fn for_preview(
        rooted: &RootedCatalog,
        id: &str,
        version: &str,
        now_unix_seconds: i64,
    ) -> Result<Self, Error> {
        let entry = rooted.authorize_install(id, version, now_unix_seconds)?;
        let preview = entry.preview.as_ref().ok_or_else(|| {
            Error::new(ErrorCode::NotInCatalog, "$.preview", "entry has no preview")
        })?;
        Ok(Self::from_entry(rooted, entry, preview, Kind::Preview))
    }

    /// Prompt for refreshing catalog metadata from `url`.
    pub fn for_catalog(url: &str) -> Result<Self, Error> {
        let origin = origin_of(url).ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidUrl,
                "$.url",
                "catalog URL is not a plain https URL",
            )
        })?;
        Ok(Self {
            origin,
            url: url.to_owned(),
            size: MAX_CATALOG_BYTES as u64,
            authors: Vec::new(),
            license: String::new(),
            features_required: Vec::new(),
            trust_key_id: String::new(),
            disclosure: NETWORK_DISCLOSURE,
            kind: Kind::Catalog,
        })
    }

    fn from_entry(
        rooted: &RootedCatalog,
        entry: &CatalogEntry,
        file: &RemoteFile,
        kind: Kind,
    ) -> Self {
        Self {
            origin: origin_of(&file.url).unwrap_or_default(),
            url: file.url.clone(),
            size: file.size,
            authors: entry.authors.clone(),
            license: entry.license.clone(),
            features_required: entry.features_required.clone(),
            trust_key_id: rooted.trusted().key_id().to_owned(),
            disclosure: NETWORK_DISCLOSURE,
            kind,
        }
    }

    /// The user approved exactly this prompt. Only this call mints a
    /// [`Consent`]; there is no default or ambient consent.
    pub fn approve(&self) -> Consent {
        Consent {
            url: self.url.clone(),
            origin: self.origin.clone(),
            kind: self.kind,
        }
    }
}

/// Explicit approval for one URL on one origin. Cannot be cloned out of a
/// prompt by a package, decoder or scene.
#[derive(Debug, Eq, PartialEq)]
pub struct Consent {
    url: String,
    origin: String,
    kind: Kind,
}

/// Cooperative Cancel: checked between every body read. Cancelling removes the
/// downloader's own incomplete files and never touches installed packages.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Bounds and retry policy. Defaults are finite everywhere.
#[derive(Clone, Debug)]
pub struct DownloadPolicy {
    /// Total attempts per file, including the first (finite, 1..=5).
    pub max_attempts: u32,
    pub max_redirects: u32,
    pub max_concurrent: usize,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    /// Wall-clock cap for one whole file.
    pub overall_timeout: Duration,
    /// Base delay; attempt `n` waits `backoff * n`.
    pub backoff: Duration,
    pub max_metadata_bytes: u64,
    pub max_package_bytes: u64,
    pub max_preview_bytes: u64,
    /// Decoded-pixel budget for previews; never above `MAX_PREVIEW_DECODED_PIXELS`.
    pub max_preview_decoded_pixels: u64,
}

impl Default for DownloadPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            max_redirects: 3,
            max_concurrent: 2,
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(30),
            overall_timeout: Duration::from_secs(30 * 60),
            backoff: Duration::from_millis(500),
            max_metadata_bytes: MAX_CATALOG_BYTES as u64,
            max_package_bytes: MAX_REMOTE_SIZE,
            max_preview_bytes: MAX_PREVIEW_BYTES,
            max_preview_decoded_pixels: MAX_PREVIEW_DECODED_PIXELS,
        }
    }
}

/// One validated GET. Deliberately minimal: no cookies, user agent detail,
/// credentials, inventory or path fields exist to leak.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Request<'a> {
    pub url: &'a str,
    /// Exact destination address chosen by the downloader after policy
    /// validation; the transport connects here (no second DNS lookup) while
    /// validating the certificate for the URL host.
    pub addr: IpAddr,
    /// Resume offset for an HTTP `Range: bytes=N-` request.
    pub range_start: Option<u64>,
    /// ETag for `If-Range` when resuming.
    pub if_range: Option<&'a str>,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
}

/// Typed transport failures. Certificate and TLS problems are never retried
/// and never bypassed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportError {
    Tls,
    Timeout,
    Connection,
    Dns,
}

pub struct Response {
    pub status: u16,
    pub content_length: Option<u64>,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    /// Parsed `Content-Range: bytes start-end/total`.
    pub content_range: Option<(u64, u64, Option<u64>)>,
    /// Raw `Location` for 3xx.
    pub location: Option<String>,
    pub body: Box<dyn Read + Send>,
}

/// Network port. The production implementation (platform HTTPS client with
/// certificate validation) is outside this crate and is not shipped yet.
pub trait Transport {
    /// Resolves `host`. Called before every request, so address changes
    /// between hops and retries are re-validated.
    fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, TransportError>;
    fn get(&self, request: &Request<'_>) -> Result<Response, TransportError>;
    /// Delay between attempts; tests override this to avoid sleeping.
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Safe-cache metadata stored beside each finalized file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CacheRecord {
    pub origin: String,
    pub trust_key_id: String,
    pub fetched_at_unix: i64,
    pub size: u64,
    pub sha256: String,
}

/// A verified-but-still-untrusted download in the cache directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fetched {
    pub path: PathBuf,
    pub record: CacheRecord,
    /// Header facts of a downloaded preview (`None` for packages).
    pub preview: Option<PreviewImage>,
}

/// Image container of a static preview.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewFormat {
    Png,
    Jpeg,
}

/// Dimensions read from a preview's header, before any decoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PreviewImage {
    pub format: PreviewFormat,
    pub width: u32,
    pub height: u32,
}

impl PreviewImage {
    /// Pixel count a decoder would allocate.
    pub const fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64
    }

    /// Bytes a decoder would allocate as RGBA8.
    pub const fn decoded_bytes(&self) -> u64 {
        self.pixels() * 4
    }
}

fn preview_error(message: &'static str) -> Error {
    Error::new(ErrorCode::PreviewRejected, "$.preview", message)
}

/// Reads a preview's container header (PNG `IHDR` or the JPEG start-of-frame) without
/// decoding pixels and enforces the decoded-image budget: at most `max_pixels` pixels
/// (clamped to [`MAX_PREVIEW_DECODED_PIXELS`]) and [`MAX_PREVIEW_DIMENSION`] per side.
/// Anything else (HTML, other formats, truncated or zero-sized headers) is rejected.
pub fn inspect_preview(bytes: &[u8], max_pixels: u64) -> Result<PreviewImage, Error> {
    let image = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png_header(bytes)?
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg_header(bytes)?
    } else {
        return Err(preview_error("preview is not a PNG or JPEG image"));
    };
    if image.width == 0 || image.height == 0 {
        return Err(preview_error("preview has a zero dimension"));
    }
    if image.width > MAX_PREVIEW_DIMENSION
        || image.height > MAX_PREVIEW_DIMENSION
        || image.pixels() > max_pixels.min(MAX_PREVIEW_DECODED_PIXELS)
    {
        return Err(preview_error("preview exceeds the decoded-image budget"));
    }
    Ok(image)
}

fn png_header(bytes: &[u8]) -> Result<PreviewImage, Error> {
    // Signature (8), IHDR length (4) = 13, type "IHDR", width, height.
    if bytes.len() < 24 || bytes[8..12] != 13_u32.to_be_bytes() || &bytes[12..16] != b"IHDR" {
        return Err(preview_error("PNG preview has no valid IHDR header"));
    }
    let be =
        |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    Ok(PreviewImage {
        format: PreviewFormat::Png,
        width: be(16),
        height: be(20),
    })
}

fn jpeg_header(bytes: &[u8]) -> Result<PreviewImage, Error> {
    let truncated = || preview_error("JPEG preview header is truncated");
    let mut at = 2;
    loop {
        // Markers may be preceded by any number of 0xFF fill bytes.
        if *bytes.get(at).ok_or_else(truncated)? != 0xff {
            return Err(preview_error("JPEG preview has a malformed marker"));
        }
        while bytes.get(at) == Some(&0xff) {
            at += 1;
        }
        let marker = *bytes.get(at).ok_or_else(truncated)?;
        at += 1;
        match marker {
            0x01 | 0xd0..=0xd7 => continue,
            0xd9 | 0xda => {
                return Err(preview_error(
                    "JPEG preview has no frame header before its data",
                ));
            }
            _ => {}
        }
        let length = usize::from(u16::from_be_bytes([
            *bytes.get(at).ok_or_else(truncated)?,
            *bytes.get(at + 1).ok_or_else(truncated)?,
        ]));
        if length < 2 {
            return Err(preview_error("JPEG preview has a malformed segment"));
        }
        let is_frame = matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc);
        if is_frame {
            // Length (2), precision (1), height (2), width (2).
            let field = |offset: usize| -> Result<u32, Error> {
                Ok(u32::from(u16::from_be_bytes([
                    *bytes.get(at + offset).ok_or_else(truncated)?,
                    *bytes.get(at + offset + 1).ok_or_else(truncated)?,
                ])))
            };
            if length < 8 {
                return Err(preview_error("JPEG preview has a malformed frame header"));
            }
            return Ok(PreviewImage {
                format: PreviewFormat::Jpeg,
                height: field(3)?,
                width: field(5)?,
            });
        }
        at += length;
    }
}

/// The consent-gated downloader.
pub struct Downloader<T: Transport> {
    transport: T,
    policy: DownloadPolicy,
    allowed_origins: Vec<String>,
    cache_dir: PathBuf,
    active: Arc<AtomicUsize>,
}

struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Removes the downloader's own temporary file on every exit path unless it
/// was finalized.
struct TempFile {
    path: PathBuf,
    keep: bool,
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct Limits {
    expected_size: u64,
    cap: u64,
}

impl<T: Transport> Downloader<T> {
    /// `cache_dir` is owned by the downloader (`*.part` temporaries and
    /// finalized `<sha256>.bin` files with `.json` records).
    pub fn new(transport: T, root: &TrustRoot, cache_dir: &Path, policy: DownloadPolicy) -> Self {
        Self {
            transport,
            policy,
            allowed_origins: root.allowed_origins().map(str::to_owned).collect(),
            cache_dir: cache_dir.to_owned(),
            active: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Downloads a catalog package. Zero requests happen without `consent`;
    /// a finalized cache hit needs no request at all.
    pub fn download_package(
        &self,
        rooted: &RootedCatalog,
        id: &str,
        version: &str,
        now_unix_seconds: i64,
        consent: &Consent,
        cancel: &CancelToken,
    ) -> Result<Fetched, Error> {
        let entry = rooted.authorize_install(id, version, now_unix_seconds)?;
        let cap = self.policy.max_package_bytes.min(MAX_REMOTE_SIZE);
        self.fetch_file(
            rooted,
            &entry.package,
            Kind::Package,
            cap,
            now_unix_seconds,
            consent,
            cancel,
        )
    }

    /// Downloads an entry's static preview (still an untrusted binary; this is
    /// not decode consent). After the exact-hash check the header is inspected
    /// with [`inspect_preview`]: a non-image or a preview over the decoded-image
    /// budget is removed from the cache and rejected with `PreviewRejected`.
    pub fn download_preview(
        &self,
        rooted: &RootedCatalog,
        id: &str,
        version: &str,
        now_unix_seconds: i64,
        consent: &Consent,
        cancel: &CancelToken,
    ) -> Result<Fetched, Error> {
        let entry = rooted.authorize_install(id, version, now_unix_seconds)?;
        let preview = entry.preview.as_ref().ok_or_else(|| {
            Error::new(ErrorCode::NotInCatalog, "$.preview", "entry has no preview")
        })?;
        let mut fetched = self.fetch_file(
            rooted,
            preview,
            Kind::Preview,
            self.policy.max_preview_bytes.min(MAX_PREVIEW_BYTES),
            now_unix_seconds,
            consent,
            cancel,
        )?;
        let bytes = fs::read(&fetched.path).map_err(io_error)?;
        match inspect_preview(&bytes, self.policy.max_preview_decoded_pixels) {
            Ok(image) => {
                fetched.preview = Some(image);
                Ok(fetched)
            }
            Err(error) => {
                let _ = fs::remove_file(fetched.path.with_extension("json"));
                let _ = fs::remove_file(&fetched.path);
                Err(error)
            }
        }
    }

    /// Fetches catalog metadata bytes (<= 16 MiB). The result is unverified:
    /// pass it to `verify_catalog_with_root`. Refresh never applies or updates
    /// pins by itself.
    pub fn fetch_catalog_bytes(
        &self,
        url: &str,
        consent: &Consent,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, Error> {
        self.check_consent(consent, url, Kind::Catalog)?;
        let _guard = self.acquire()?;
        let cap = self.policy.max_metadata_bytes.min(MAX_CATALOG_BYTES as u64);
        let mut sink = Vec::new();
        self.transfer(url, None, cap, cancel, &mut MemorySink(&mut sink))?;
        Ok(sink)
    }

    fn check_consent(&self, consent: &Consent, url: &str, kind: Kind) -> Result<(), Error> {
        let matches = consent.kind == kind
            && consent.url == url
            && origin_of(url).as_deref() == Some(consent.origin.as_str());
        if matches {
            Ok(())
        } else {
            Err(Error::new(
                ErrorCode::ConsentRequired,
                "$.consent",
                "explicit network approval for this exact file is required",
            ))
        }
    }

    fn acquire(&self) -> Result<ActiveGuard, Error> {
        let previous = self.active.fetch_add(1, Ordering::SeqCst);
        if previous >= self.policy.max_concurrent.max(1) {
            self.active.fetch_sub(1, Ordering::SeqCst);
            return Err(Error::new(
                ErrorCode::DownloadBusy,
                "$",
                "too many concurrent downloads",
            ));
        }
        Ok(ActiveGuard(self.active.clone()))
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_file(
        &self,
        rooted: &RootedCatalog,
        file: &RemoteFile,
        kind: Kind,
        cap: u64,
        now_unix_seconds: i64,
        consent: &Consent,
        cancel: &CancelToken,
    ) -> Result<Fetched, Error> {
        self.check_consent(consent, &file.url, kind)?;
        if file.size == 0 || file.size > cap {
            return Err(Error::new(
                ErrorCode::ResponseTooLarge,
                "$.size",
                "declared size exceeds the download budget",
            ));
        }
        let origin = origin_of(&file.url).unwrap_or_default();
        let record = CacheRecord {
            origin,
            trust_key_id: rooted.trusted().key_id().to_owned(),
            fetched_at_unix: now_unix_seconds,
            size: file.size,
            sha256: file.sha256.to_ascii_lowercase(),
        };
        fs::create_dir_all(&self.cache_dir).map_err(io_error)?;
        let final_path = self.cache_dir.join(format!("{}.bin", record.sha256));
        if let Some(cached) = self.cached(&final_path, file) {
            return Ok(Fetched {
                path: final_path,
                record: cached.unwrap_or(record),
                preview: None,
            });
        }
        let _guard = self.acquire()?;
        let temp_path =
            self.cache_dir
                .join(format!("{}.{}.part", record.sha256, std::process::id()));
        let mut temp = TempFile {
            path: temp_path,
            keep: false,
        };
        let mut sink = FileSink::create(&temp.path)?;
        let limits = Limits {
            expected_size: file.size,
            cap,
        };
        self.transfer_limited(&file.url, &limits, cancel, &mut sink)?;
        let bytes = sink.finish()?;
        // Exact whole-file verification before the file is ever finalized.
        verify_file(&temp.path, file, bytes)?;
        fs::rename(&temp.path, &final_path).map_err(io_error)?;
        temp.keep = true;
        write_record(&final_path, &record)?;
        Ok(Fetched {
            path: final_path,
            record,
            preview: None,
        })
    }

    /// `Some(Some(record))` / `Some(None)` when a finalized file already
    /// verifies; `None` otherwise (a bad cached file is replaced).
    fn cached(&self, path: &Path, file: &RemoteFile) -> Option<Option<CacheRecord>> {
        let len = fs::metadata(path).ok()?.len();
        if verify_file(path, file, len).is_err() {
            let _ = fs::remove_file(path);
            return None;
        }
        let record = fs::read(path.with_extension("json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CacheRecord>(&bytes).ok());
        Some(record)
    }

    fn transfer(
        &self,
        url: &str,
        _unused: Option<()>,
        cap: u64,
        cancel: &CancelToken,
        sink: &mut dyn Sink,
    ) -> Result<(), Error> {
        let limits = Limits {
            expected_size: 0,
            cap,
        };
        self.transfer_limited(url, &limits, cancel, sink)
    }

    /// Attempt loop with bounded retries and validated resume.
    fn transfer_limited(
        &self,
        url: &str,
        limits: &Limits,
        cancel: &CancelToken,
        sink: &mut dyn Sink,
    ) -> Result<(), Error> {
        let started = Instant::now();
        let attempts = self.policy.max_attempts.clamp(1, 5);
        let mut etag: Option<String> = None;
        let mut last = Error::new(ErrorCode::NetworkFailure, "$", "download failed");
        for attempt in 1..=attempts {
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            if started.elapsed() > self.policy.overall_timeout {
                return Err(Error::new(
                    ErrorCode::NetworkFailure,
                    "$",
                    "download exceeded the overall time limit",
                ));
            }
            match self.attempt(url, limits, cancel, sink, &mut etag, started) {
                Ok(()) => return Ok(()),
                Err(Failure::Fatal(error)) => return Err(error),
                Err(Failure::Retry(error)) => {
                    last = error;
                    if attempt < attempts {
                        self.transport.sleep(self.policy.backoff * attempt);
                    }
                }
            }
        }
        Err(last)
    }

    fn attempt(
        &self,
        url: &str,
        limits: &Limits,
        cancel: &CancelToken,
        sink: &mut dyn Sink,
        etag: &mut Option<String>,
        started: Instant,
    ) -> Result<(), Failure> {
        let have = sink.len();
        let resume = (have > 0 && etag.is_some()).then_some(have);
        if have > 0 && resume.is_none() {
            // No strong validator: restart from zero.
            sink.reset().map_err(Failure::Fatal)?;
        }
        let have = sink.len();
        let mut response = self.follow(url, resume, etag.as_deref())?;
        let status = response.status;
        let mut offset = have;
        match (status, resume) {
            (200, _) => {
                if have > 0 {
                    sink.reset().map_err(Failure::Fatal)?;
                    offset = 0;
                }
            }
            (206, Some(start)) => {
                let valid = response.content_range.is_some_and(|(from, to, total)| {
                    from == start
                        && to >= from
                        && total.is_none_or(|total| to < total)
                        && (limits.expected_size == 0 || total == Some(limits.expected_size))
                }) && response.etag.is_some()
                    && response.etag == *etag;
                if !valid {
                    sink.reset().map_err(Failure::Fatal)?;
                    *etag = None;
                    return Err(Failure::Retry(Error::new(
                        ErrorCode::ResumeInvalid,
                        "$",
                        "range response failed validation; restarting from zero",
                    )));
                }
            }
            (429 | 500 | 502 | 503 | 504, _) => {
                return Err(Failure::Retry(Error::new(
                    ErrorCode::HttpStatus,
                    "$",
                    "server asked to retry later",
                )));
            }
            _ => {
                return Err(Failure::Fatal(Error::new(
                    ErrorCode::HttpStatus,
                    "$",
                    "unexpected HTTP status",
                )));
            }
        }
        if let Some(content_type) = &response.content_type {
            let lowered = content_type.to_ascii_lowercase();
            if lowered.starts_with("text/") || lowered.contains("html") {
                return Err(Failure::Fatal(Error::new(
                    ErrorCode::ContentTypeRejected,
                    "$",
                    "response is a web page, not a package or catalog",
                )));
            }
        }
        if status == 200 {
            *etag = response.etag.clone().filter(|tag| !tag.starts_with("W/"));
        }
        let remaining_cap = limits.cap.saturating_sub(offset);
        if limits.expected_size > 0 {
            let expected_remaining = limits.expected_size.saturating_sub(offset);
            if let Some(declared) = response.content_length
                && declared != expected_remaining
            {
                return Err(Failure::Fatal(Error::new(
                    ErrorCode::SizeMismatch,
                    "$",
                    "Content-Length differs from the signed size",
                )));
            }
        } else if let Some(declared) = response.content_length
            && declared > remaining_cap
        {
            return Err(Failure::Fatal(Error::new(
                ErrorCode::ResponseTooLarge,
                "$",
                "Content-Length exceeds the byte cap",
            )));
        }
        let allowed = if limits.expected_size > 0 {
            limits.expected_size.saturating_sub(offset)
        } else {
            remaining_cap
        };
        let mut received: u64 = 0;
        let mut buffer = [0u8; 16 * 1024];
        loop {
            if cancel.is_cancelled() {
                return Err(Failure::Fatal(cancelled()));
            }
            if started.elapsed() > self.policy.overall_timeout {
                return Err(Failure::Fatal(Error::new(
                    ErrorCode::NetworkFailure,
                    "$",
                    "download exceeded the overall time limit",
                )));
            }
            let read = match response.body.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => {
                    // Keep what arrived; the next attempt may resume it.
                    return Err(Failure::Retry(Error::new(
                        ErrorCode::NetworkFailure,
                        "$",
                        "connection lost while downloading",
                    )));
                }
            };
            received += read as u64;
            if received > allowed {
                // Never write bytes past the cap (chunked/lying servers).
                return Err(Failure::Fatal(Error::new(
                    ErrorCode::ResponseTooLarge,
                    "$",
                    "response exceeded the expected size",
                )));
            }
            sink.write(&buffer[..read]).map_err(Failure::Fatal)?;
        }
        if limits.expected_size > 0 && offset + received != limits.expected_size {
            return Err(Failure::Retry(Error::new(
                ErrorCode::SizeMismatch,
                "$",
                "response ended before the signed size",
            )));
        }
        Ok(())
    }

    /// Resolves, validates and requests with every redirect re-validated.
    fn follow(
        &self,
        url: &str,
        range_start: Option<u64>,
        if_range: Option<&str>,
    ) -> Result<Response, Failure> {
        let mut current = url.to_owned();
        for _ in 0..=self.policy.max_redirects {
            let addr = self.validate_destination(&current)?;
            let request = Request {
                url: &current,
                addr,
                range_start,
                if_range: if_range.filter(|_| range_start.is_some()),
                connect_timeout: self.policy.connect_timeout,
                read_timeout: self.policy.read_timeout,
            };
            let response = self.transport.get(&request).map_err(transport_failure)?;
            if (300..400).contains(&response.status) {
                let location = response.location.as_deref().ok_or_else(|| {
                    Failure::Fatal(Error::new(
                        ErrorCode::RedirectRejected,
                        "$",
                        "redirect without a location",
                    ))
                })?;
                current = resolve_location(&current, location).ok_or_else(|| {
                    Failure::Fatal(Error::new(
                        ErrorCode::RedirectRejected,
                        "$",
                        "redirect target is not a plain https URL",
                    ))
                })?;
                continue;
            }
            return Ok(response);
        }
        Err(Failure::Fatal(Error::new(
            ErrorCode::RedirectRejected,
            "$",
            "too many redirects",
        )))
    }

    /// Parsed-origin allowlist plus resolved-address policy; run before every
    /// request, including each redirect hop and each retry.
    fn validate_destination(&self, url: &str) -> Result<IpAddr, Failure> {
        let fatal = |code, message| Failure::Fatal(Error::new(code, "$", message));
        let origin = origin_of(url).ok_or_else(|| {
            fatal(
                ErrorCode::UnauthorizedOrigin,
                "URL is not a plain https URL without userinfo",
            )
        })?;
        if !self.allowed_origins.contains(&origin) {
            return Err(fatal(
                ErrorCode::UnauthorizedOrigin,
                "origin is not approved; a new approval is required",
            ));
        }
        let host = origin
            .strip_prefix("https://")
            .map(|authority| match authority.rsplit_once(':') {
                Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
                _ => authority,
            })
            .unwrap_or_default();
        let addresses = match host.parse::<IpAddr>() {
            Ok(literal) => vec![literal],
            Err(_) => self.transport.resolve(host).map_err(transport_failure)?,
        };
        if addresses.is_empty() {
            return Err(Failure::Retry(Error::new(
                ErrorCode::NetworkFailure,
                "$",
                "host did not resolve",
            )));
        }
        // Every resolved address must be public: a mixed answer is rejected.
        if addresses.iter().any(|address| !is_public(*address)) {
            return Err(fatal(
                ErrorCode::PrivateAddress,
                "destination resolves to a local or private address",
            ));
        }
        Ok(addresses[0])
    }
}

enum Failure {
    Retry(Error),
    Fatal(Error),
}

fn cancelled() -> Error {
    Error::new(ErrorCode::Cancelled, "$", "download cancelled")
}

fn io_error(_: std::io::Error) -> Error {
    Error::new(
        ErrorCode::DownloadIo,
        "$",
        "download cache file operation failed",
    )
}

fn transport_failure(error: TransportError) -> Failure {
    match error {
        // Never retried, never bypassed.
        TransportError::Tls => Failure::Fatal(Error::new(
            ErrorCode::TlsFailure,
            "$",
            "certificate or TLS validation failed",
        )),
        TransportError::Timeout | TransportError::Connection | TransportError::Dns => {
            Failure::Retry(Error::new(
                ErrorCode::NetworkFailure,
                "$",
                "network request failed",
            ))
        }
    }
}

/// Resolves an absolute `https://` or absolute-path `Location`.
fn resolve_location(current: &str, location: &str) -> Option<String> {
    if location.starts_with("https://") {
        return Some(location.to_owned());
    }
    if location.starts_with('/') && !location.starts_with("//") {
        let origin = origin_of(current)?;
        return Some(format!("{origin}{location}"));
    }
    None
}

/// Global-unicast-ish check: rejects loopback, private, link-local, CGNAT,
/// multicast, documentation-free reserved ranges, ULA and v4-mapped private.
pub(crate) fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(a: Ipv4Addr) -> bool {
    let [o0, o1, ..] = a.octets();
    !(a.is_unspecified()
        || a.is_loopback()
        || a.is_private()
        || a.is_link_local()
        || a.is_broadcast()
        || a.is_multicast()
        || o0 == 0
        || (o0 == 100 && (64..=127).contains(&o1))
        || (o0 == 192 && o1 == 0 && a.octets()[2] == 0)
        || o0 >= 240)
}

fn is_public_v6(a: Ipv6Addr) -> bool {
    if let Some(v4) = a.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let first = a.segments()[0];
    !(a.is_unspecified()
        || a.is_loopback()
        || a.is_multicast()
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80
        || (first & 0xffc0) == 0xfec0)
}

trait Sink {
    fn len(&self) -> u64;
    fn write(&mut self, bytes: &[u8]) -> Result<(), Error>;
    fn reset(&mut self) -> Result<(), Error>;
}

struct MemorySink<'a>(&'a mut Vec<u8>);

impl Sink for MemorySink<'_> {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn reset(&mut self) -> Result<(), Error> {
        self.0.clear();
        Ok(())
    }
}

struct FileSink {
    file: File,
    path: PathBuf,
    len: u64,
}

impl FileSink {
    /// `create_new`: a private temporary file that never reuses another
    /// process's data.
    fn create(path: &Path) -> Result<Self, Error> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(io_error)?;
        Ok(Self {
            file,
            path: path.to_owned(),
            len: 0,
        })
    }

    fn finish(mut self) -> Result<u64, Error> {
        self.file.flush().map_err(io_error)?;
        self.file.sync_all().map_err(io_error)?;
        Ok(self.len)
    }
}

impl Sink for FileSink {
    fn len(&self) -> u64 {
        self.len
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.file.write_all(bytes).map_err(io_error)?;
        self.len += bytes.len() as u64;
        Ok(())
    }

    fn reset(&mut self) -> Result<(), Error> {
        self.file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&self.path)
            .map_err(io_error)?;
        self.len = 0;
        Ok(())
    }
}

/// Streams the file once: exact counted size and whole-file SHA-256.
fn verify_file(path: &Path, expected: &RemoteFile, counted: u64) -> Result<(), Error> {
    if counted != expected.size {
        return Err(Error::new(
            ErrorCode::SizeMismatch,
            "$.size",
            "downloaded size differs from the signed size",
        ));
    }
    let mut file = File::open(path).map_err(io_error)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let read = file.read(&mut buffer).map_err(io_error)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
    if total != expected.size {
        return Err(Error::new(
            ErrorCode::SizeMismatch,
            "$.size",
            "downloaded size differs from the signed size",
        ));
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if !digest.eq_ignore_ascii_case(&expected.sha256) {
        return Err(Error::new(
            ErrorCode::HashMismatch,
            "$.sha256",
            "downloaded bytes do not match the signed SHA-256",
        ));
    }
    Ok(())
}

/// Atomic sidecar write: temp then rename.
fn write_record(final_path: &Path, record: &CacheRecord) -> Result<(), Error> {
    let json =
        serde_json::to_vec(record).map_err(|_| io_error(std::io::ErrorKind::Other.into()))?;
    let temp = final_path.with_extension("json.part");
    fs::write(&temp, json).map_err(io_error)?;
    fs::rename(&temp, final_path.with_extension("json")).map_err(io_error)
}
