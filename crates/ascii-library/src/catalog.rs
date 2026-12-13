use std::collections::BTreeSet;

use ascii_package::{Capability, Manifest, Source};
use semver::Version;
use serde::Deserialize;

use crate::error::{Error, ErrorCode};

/// Catalog files are bounded before any parsing (16 MiB, inclusive).
pub const MAX_CATALOG_BYTES: usize = 16 * 1024 * 1024;
/// Closed schema maximum entry count (inclusive).
pub const MAX_CATALOG_ENTRIES: usize = 10_000;
/// Implementation limit: nested JSON object/array depth.
pub const MAX_CATALOG_JSON_DEPTH: usize = 8;
/// Schema transport maximum for package/preview sizes: 1 GiB. The downloader
/// applies stricter budgets (for example for previews).
pub const MAX_REMOTE_SIZE: u64 = 1_073_741_824;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum SourceKind {
    Scene,
    Image,
    Video,
    AsciiClip,
    RenderedVideo,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RemoteFile {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CatalogEntry {
    pub id: String,
    pub version: String,
    pub name: String,
    pub summary: String,
    pub source_kind: SourceKind,
    pub license: String,
    pub authors: Vec<String>,
    pub tags: Vec<String>,
    pub engine_min_version: String,
    pub features_required: Vec<String>,
    pub capabilities_required: Vec<String>,
    pub capabilities_optional: Vec<String>,
    pub package: RemoteFile,
    #[serde(default)]
    pub preview: Option<RemoteFile>,
}

/// Closed draft catalog 1.0 document. Unknown fields reject at every level.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub catalog_version: String,
    pub catalog_id: String,
    pub sequence: u64,
    pub published_at: String,
    pub expires_at: String,
    pub entries: Vec<CatalogEntry>,
}

/// Freshness decision, independent of the cryptographic decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Freshness {
    Fresh,
    /// `now >= expires_at`: browsable with a warning, no new remote installs.
    Expired,
    /// `now < published_at`: clock skew or a forward-dated catalog.
    NotYetPublished,
}

impl Catalog {
    /// `published_at` as Unix seconds (validated during verification).
    pub fn published_unix(&self) -> i64 {
        parse_utc(&self.published_at).unwrap_or(i64::MAX)
    }

    /// `expires_at` as Unix seconds (validated during verification).
    pub fn expires_unix(&self) -> i64 {
        parse_utc(&self.expires_at).unwrap_or(i64::MIN)
    }

    /// Entries that are not documentation-only placeholders.
    pub fn installable_entries(&self) -> impl Iterator<Item = &CatalogEntry> {
        self.entries
            .iter()
            .filter(|entry| !entry.is_documentation_placeholder())
    }
}

impl CatalogEntry {
    /// True for the schema document's illustrative shape: an `.invalid` host or
    /// a hash made of one repeated character. Never a real release receipt.
    pub fn is_documentation_placeholder(&self) -> bool {
        [Some(&self.package), self.preview.as_ref()]
            .into_iter()
            .flatten()
            .any(|file| {
                host_of(&file.url)
                    .is_some_and(|host| host == "invalid" || host.ends_with(".invalid"))
                    || is_repeated_hash(&file.sha256)
            })
    }

    /// Metadata is not proof: after download, the real manifest must agree with
    /// the signed entry or remote installation is blocked.
    pub fn check_manifest_agreement(&self, manifest: &Manifest) -> Result<(), Error> {
        let mismatch = |location: &str| {
            Err(Error::new(
                ErrorCode::ManifestMismatch,
                location,
                "downloaded manifest disagrees with the signed catalog entry",
            ))
        };
        if manifest.id != self.id {
            return mismatch("$.id");
        }
        if manifest.version != self.version {
            return mismatch("$.version");
        }
        if manifest.name != self.name {
            return mismatch("$.name");
        }
        if manifest.summary != self.summary {
            return mismatch("$.summary");
        }
        if manifest.license != self.license {
            return mismatch("$.license");
        }
        let kind = match manifest.source {
            Source::Scene { .. } => SourceKind::Scene,
            Source::Image { .. } => SourceKind::Image,
            Source::Video { .. } => SourceKind::Video,
            Source::AsciiClip { .. } => SourceKind::AsciiClip,
            Source::RenderedVideo { .. } => SourceKind::RenderedVideo,
        };
        if kind != self.source_kind {
            return mismatch("$.source_kind");
        }
        if manifest.engine.min_version != self.engine_min_version {
            return mismatch("$.engine_min_version");
        }
        let names: Vec<&str> = manifest.authors.iter().map(|a| a.name.as_str()).collect();
        if names != self.authors.iter().map(String::as_str).collect::<Vec<_>>() {
            return mismatch("$.authors");
        }
        if as_set(&manifest.tags) != as_set(&self.tags) {
            return mismatch("$.tags");
        }
        if as_set(&manifest.engine.features_required) != as_set(&self.features_required) {
            return mismatch("$.features_required");
        }
        let capability_names = |list: &[Capability]| -> BTreeSet<String> {
            list.iter()
                .filter_map(|capability| serde_json::to_value(capability).ok())
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect()
        };
        if capability_names(&manifest.capabilities.required) != as_set(&self.capabilities_required)
        {
            return mismatch("$.capabilities_required");
        }
        if capability_names(&manifest.capabilities.optional) != as_set(&self.capabilities_optional)
        {
            return mismatch("$.capabilities_optional");
        }
        Ok(())
    }
}

fn as_set(items: &[String]) -> BTreeSet<String> {
    items.iter().cloned().collect()
}

pub(crate) fn freshness(catalog: &Catalog, now_unix_seconds: i64) -> Freshness {
    if now_unix_seconds < catalog.published_unix() {
        Freshness::NotYetPublished
    } else if now_unix_seconds >= catalog.expires_unix() {
        Freshness::Expired
    } else {
        Freshness::Fresh
    }
}

pub(crate) fn parse_and_validate(bytes: &[u8]) -> Result<Catalog, Error> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Error::new(ErrorCode::CatalogNotUtf8, "$", "catalog is not valid UTF-8"))?;
    check_json_depth(text.as_bytes())?;
    // Derived deserializers reject duplicate and unknown keys at every level.
    let catalog: Catalog = serde_json::from_str(text).map_err(|error| {
        Error::new(
            ErrorCode::JsonMalformed,
            format!("line {} column {}", error.line(), error.column()),
            "catalog is not a closed JSON document with unique known keys",
        )
    })?;
    validate(&catalog)?;
    Ok(catalog)
}

fn check_json_depth(bytes: &[u8]) -> Result<(), Error> {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for byte in bytes {
        if in_string {
            match (escaped, *byte) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_CATALOG_JSON_DEPTH {
                    return Err(Error::new(
                        ErrorCode::JsonTooDeep,
                        "$",
                        "JSON nesting exceeds the catalog depth limit",
                    ));
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

fn schema(location: String, message: &'static str) -> Error {
    Error::new(ErrorCode::SchemaViolation, location, message)
}

fn text(value: &str, min: usize, max: usize, location: String) -> Result<(), Error> {
    let count = value.chars().count();
    if count < min || count > max {
        return Err(schema(
            location,
            "string length is outside the schema bounds",
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(schema(location, "control characters are not allowed"));
    }
    Ok(())
}

fn validate(catalog: &Catalog) -> Result<(), Error> {
    if catalog.catalog_version != "1.0" {
        return Err(schema(
            "$.catalog_version".into(),
            "only catalog version 1.0 is supported",
        ));
    }
    text(&catalog.catalog_id, 1, 120, "$.catalog_id".into())?;
    if catalog.sequence < 1 {
        return Err(schema("$.sequence".into(), "sequence must be at least 1"));
    }
    if catalog.entries.len() > MAX_CATALOG_ENTRIES {
        return Err(Error::new(
            ErrorCode::TooManyEntries,
            "$.entries",
            "catalog has more than 10000 entries",
        ));
    }
    let published = parse_utc(&catalog.published_at).ok_or_else(|| {
        Error::new(
            ErrorCode::InvalidTimestamp,
            "$.published_at",
            "not a real UTC instant (YYYY-MM-DDTHH:MM:SS[.f]Z)",
        )
    })?;
    let expires = parse_utc(&catalog.expires_at).ok_or_else(|| {
        Error::new(
            ErrorCode::InvalidTimestamp,
            "$.expires_at",
            "not a real UTC instant (YYYY-MM-DDTHH:MM:SS[.f]Z)",
        )
    })?;
    if expires <= published {
        return Err(Error::new(
            ErrorCode::TimestampOrder,
            "$.expires_at",
            "expires_at must be after published_at",
        ));
    }
    let mut seen = BTreeSet::new();
    for (index, entry) in catalog.entries.iter().enumerate() {
        let at = |field: &str| format!("$.entries[{index}].{field}");
        validate_entry(entry, &at)?;
        let version = Version::parse(&entry.version).map_err(|_| unreachable_semver(&at))?;
        let key = (
            entry.id.clone(),
            version.major,
            version.minor,
            version.patch,
            version.pre.to_string(),
        );
        if !seen.insert(key) {
            return Err(Error::new(
                ErrorCode::DuplicateEntry,
                at("id"),
                "duplicate id and version pair",
            ));
        }
    }
    Ok(())
}

fn unreachable_semver(at: &dyn Fn(&str) -> String) -> Error {
    schema(at("version"), "version is not valid SemVer")
}

fn validate_entry(entry: &CatalogEntry, at: &dyn Fn(&str) -> String) -> Result<(), Error> {
    text(&entry.id, 1, 120, at("id"))?;
    if !valid_package_id(&entry.id) {
        return Err(schema(at("id"), "id violates package ID syntax"));
    }
    text(&entry.version, 1, 80, at("version"))?;
    Version::parse(&entry.version).map_err(|_| unreachable_semver(at))?;
    text(&entry.name, 1, 120, at("name"))?;
    text(&entry.summary, 1, 300, at("summary"))?;
    text(&entry.license, 1, 120, at("license"))?;
    list(&entry.authors, 1, 16, 120, at("authors"), |_| true)?;
    list(&entry.tags, 0, 16, 40, at("tags"), valid_tag)?;
    text(&entry.engine_min_version, 1, 80, at("engine_min_version"))?;
    Version::parse(&entry.engine_min_version).map_err(|_| {
        schema(
            at("engine_min_version"),
            "engine_min_version is not valid SemVer",
        )
    })?;
    list(
        &entry.features_required,
        0,
        32,
        80,
        at("features_required"),
        valid_feature,
    )?;
    list(
        &entry.capabilities_required,
        0,
        16,
        80,
        at("capabilities_required"),
        valid_feature,
    )?;
    list(
        &entry.capabilities_optional,
        0,
        16,
        80,
        at("capabilities_optional"),
        valid_feature,
    )?;
    if entry
        .capabilities_required
        .iter()
        .any(|name| entry.capabilities_optional.contains(name))
    {
        return Err(schema(
            at("capabilities_optional"),
            "a capability cannot be both required and optional",
        ));
    }
    let scene_feature = entry.features_required.iter().any(|f| f == "scene-v1");
    if (entry.source_kind == SourceKind::Scene) != scene_feature {
        return Err(Error::new(
            ErrorCode::SourceFeatureMismatch,
            at("features_required"),
            "scene-v1 must be required exactly for scene source kind",
        ));
    }
    remote(&entry.package, &at("package"))?;
    if let Some(preview) = &entry.preview {
        remote(preview, &at("preview"))?;
    }
    Ok(())
}

fn list(
    items: &[String],
    min: usize,
    max_items: usize,
    max_chars: usize,
    location: String,
    syntax: fn(&str) -> bool,
) -> Result<(), Error> {
    if items.len() < min || items.len() > max_items {
        return Err(schema(
            location,
            "array length is outside the schema bounds",
        ));
    }
    let mut unique = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        text(item, 1, max_chars, format!("{location}[{index}]"))?;
        if !syntax(item) {
            return Err(schema(
                format!("{location}[{index}]"),
                "item violates its syntax rule",
            ));
        }
        if !unique.insert(item) {
            return Err(schema(
                format!("{location}[{index}]"),
                "duplicate array item",
            ));
        }
    }
    Ok(())
}

fn remote(file: &RemoteFile, location: &str) -> Result<(), Error> {
    let url_at = format!("{location}.url");
    if file.url.len() > 2048 {
        return Err(Error::new(
            ErrorCode::InvalidUrl,
            url_at,
            "url exceeds 2048 bytes",
        ));
    }
    if !valid_https_url(&file.url) {
        return Err(Error::new(
            ErrorCode::InvalidUrl,
            url_at,
            "url must be https without userinfo, whitespace or control characters",
        ));
    }
    if file.sha256.len() != 64
        || !file
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(schema(
            format!("{location}.sha256"),
            "sha256 must be 64 lowercase hex characters",
        ));
    }
    if file.size < 1 || file.size > MAX_REMOTE_SIZE {
        return Err(schema(
            format!("{location}.size"),
            "size must be 1..=1073741824",
        ));
    }
    Ok(())
}

fn valid_package_id(id: &str) -> bool {
    // ^[a-z0-9]+(?:[.-][a-z0-9]+)+$
    let mut segments = 0;
    for segment in id.split(['.', '-']) {
        if segment.is_empty()
            || !segment
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        {
            return false;
        }
        segments += 1;
    }
    segments >= 2
}

fn valid_tag(tag: &str) -> bool {
    // ^[a-z0-9]+(?:-[a-z0-9]+)*$
    tag.split('-').all(|segment| {
        !segment.is_empty()
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

fn valid_feature(name: &str) -> bool {
    // ^[a-z0-9][a-z0-9./-]*$
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'/' | b'-')
        })
}

pub(crate) fn host_of(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(host, port)| {
            if port.bytes().all(|byte| byte.is_ascii_digit()) {
                host
            } else {
                authority
            }
        });
    Some(host.to_ascii_lowercase())
}

fn valid_https_url(url: &str) -> bool {
    if url
        .bytes()
        .any(|byte| byte <= b' ' || byte == 0x7f || byte == b'\\' || !byte.is_ascii())
    {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty() && !authority.contains('@') && host_of(url).is_some_and(|h| !h.is_empty())
}

fn is_repeated_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| Some(byte) == hash.bytes().next())
}

/// Strict RFC 3339 UTC parser: `YYYY-MM-DDTHH:MM:SS[.fraction]Z`, real calendar
/// dates only, no offsets, no leap seconds. Returns Unix seconds.
pub(crate) fn parse_utc(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.len() < 20 || !value.is_ascii() || *bytes.last()? != b'Z' {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let slice = bytes.get(range)?;
        if slice.iter().all(u8::is_ascii_digit) {
            std::str::from_utf8(slice).ok()?.parse().ok()
        } else {
            None
        }
    };
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    let fraction = &bytes[19..bytes.len() - 1];
    if !fraction.is_empty()
        && (fraction[0] != b'.'
            || fraction.len() < 2
            || !fraction[1..].iter().all(u8::is_ascii_digit))
    {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if year < 1 || day < 1 || day > days_in_month || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}
