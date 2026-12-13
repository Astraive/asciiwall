//! Library subcommands (CLI-004): list, search, catalog refresh, download and remove.
//!
//! Search is local: it reads installed metadata and the last cached catalog and never opens a
//! connection. Catalog refresh and download are explicit opt-in network operations that honor
//! `--offline`, require an approved https origin and a host-supplied certificate-validating
//! transport, verify size and SHA-256 before anything is stored, and never apply the result.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use ascii_core::CancellationToken;
use ascii_runtime::catalog::{
    ApprovedOrigin, CancelFlag, CatalogClient, CatalogError, CatalogLimits, CatalogPolicy,
    CatalogRequest, CatalogTransport, CatalogUrl, PackageId, TransportFailure, UserAction,
};
use ascii_runtime::storage::{Storage, StorageRoots};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::diagnostic::CliError;
use crate::package::{self, Report};

const CATALOG_FILE: &str = "index.json";
const ACTIVE_FILE: &str = "active-wallpapers.json";
const MAX_STATE_BYTES: u64 = 1024 * 1024;
const MAX_CATALOG_ENTRIES: usize = 10_000;

/// Placeholder transport type for builds without an HTTPS stack (`None` is passed instead).
pub struct NoTransport;

impl CatalogTransport for NoTransport {
    fn certificate_validation(&self) -> ascii_runtime::catalog::CertificateValidation {
        ascii_runtime::catalog::CertificateValidation::PlatformRoots
    }

    fn send(
        &mut self,
        _request: &ascii_runtime::catalog::TransportRequest,
        _cancel: &CancelFlag,
    ) -> Result<ascii_runtime::catalog::TransportResponse, TransportFailure> {
        Err(TransportFailure::Connect)
    }
}

/// Explicit network opt-in for one invocation.
#[derive(Clone, Debug, Default)]
pub struct NetworkRequest {
    /// `--offline` was given: no request may be made.
    pub offline: bool,
    /// `--allow-network` was given.
    pub allow_network: bool,
    /// `--catalog-origin`, an `https://host[:port]` origin.
    pub origin: Option<String>,
}

fn clip(text: &str) -> String {
    text.chars().take(200).collect()
}

fn io_error(message: &'static str, error: &io::Error) -> CliError {
    if error.kind() == io::ErrorKind::PermissionDenied {
        CliError::permission(message)
    } else {
        CliError::io(message)
    }
}

fn storage_error(error: &ascii_runtime::storage::StorageError) -> CliError {
    CliError::dynamic(
        8,
        "library.storage",
        "io",
        format!("local library storage failed: {error}"),
    )
}

fn catalog_error(error: CatalogError) -> CliError {
    match error {
        CatalogError::Cancelled => CliError::cancelled("catalog request cancelled"),
        CatalogError::PayloadTooLarge => {
            CliError::resource("catalog response exceeds its size limit")
        }
        CatalogError::OriginNotApproved | CatalogError::RedirectRefused => {
            CliError::dynamic(5, "library.origin-refused", "permission", error.to_string())
        }
        CatalogError::InvalidUrl(_)
        | CatalogError::InvalidPolicy(_)
        | CatalogError::InvalidPackageId => {
            CliError::dynamic(3, "library.catalog-policy", "validation", error.to_string())
        }
        other => CliError::network("library.network", other.to_string()),
    }
}

// ---------------------------------------------------------------------------------------------
// Installed metadata
// ---------------------------------------------------------------------------------------------

/// One installed package as listed.
#[derive(Clone, Debug)]
pub struct InstalledPackage {
    pub id: String,
    pub version: String,
    pub sha256: String,
    pub name: Option<String>,
    pub summary: Option<String>,
    pub tags: Vec<String>,
    pub authors: Vec<String>,
    pub provenance_base: Option<(String, String)>,
}

fn installed_tree(roots: &StorageRoots, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(roots.library.clone(), |path, part| path.join(part))
}

fn read_bounded(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds its size limit",
        ));
    }
    Ok(Some(bytes))
}

/// Lists installed packages from the authoritative registry, reading each installed manifest.
pub fn installed(roots: &StorageRoots) -> Result<Vec<InstalledPackage>, CliError> {
    let storage = Storage::new(roots.clone());
    let registry = storage
        .load_registry()
        .map_err(|error| storage_error(&error))?;
    let mut list = Vec::new();
    for (id, entry) in &registry.packages {
        let manifest = read_bounded(
            &installed_tree(roots, &entry.relative_path).join("manifest.json"),
            1_048_576,
        )
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let text = |key: &str| manifest.as_ref()?.get(key)?.as_str().map(clip);
        let strings = |key: &str, field: Option<&str>| -> Vec<String> {
            manifest
                .as_ref()
                .and_then(|m| m.get(key))
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| match field {
                            Some(f) => item.get(f).and_then(Value::as_str),
                            None => item.as_str(),
                        })
                        .map(clip)
                        .take(16)
                        .collect()
                })
                .unwrap_or_default()
        };
        let provenance_base = manifest.as_ref().and_then(|m| {
            let p = m.get("provenance")?;
            Some((
                p.get("base_id")?.as_str()?.to_owned(),
                p.get("base_version")?.as_str()?.to_owned(),
            ))
        });
        list.push(InstalledPackage {
            id: id.clone(),
            version: entry.package_version.clone(),
            sha256: entry.sha256.clone(),
            name: text("name"),
            summary: text("summary"),
            tags: strings("tags", None),
            authors: strings("authors", Some("name")),
            provenance_base,
        });
    }
    Ok(list)
}

/// Wallpaper assignments that reference installed packages (written by the controller).
fn active_references(roots: &StorageRoots) -> Result<Vec<(String, String)>, CliError> {
    let path = roots.data.join(ACTIVE_FILE);
    let unreadable = || {
        CliError::dynamic(
            8,
            "library.active-state-unreadable",
            "io",
            "active wallpaper references cannot be read; refusing to change the library",
        )
    };
    let Some(bytes) = read_bounded(&path, MAX_STATE_BYTES).map_err(|_| unreadable())? else {
        return Ok(Vec::new());
    };
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| unreadable())?;
    let active = value
        .get("active")
        .and_then(Value::as_array)
        .ok_or_else(unreadable)?;
    active
        .iter()
        .map(|item| {
            Ok((
                item.get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(unreadable)?
                    .to_owned(),
                item.get("version")
                    .and_then(Value::as_str)
                    .ok_or_else(unreadable)?
                    .to_owned(),
            ))
        })
        .collect()
}

/// `library list`: installed local metadata.
pub fn list(roots: &StorageRoots) -> Result<Report, CliError> {
    let packages = installed(roots)?;
    let active = active_references(roots).unwrap_or_default();
    let mut human = String::new();
    let items: Vec<Value> = packages
        .iter()
        .map(|p| {
            let is_active = active.iter().any(|(id, v)| *id == p.id && *v == p.version);
            human.push_str(&format!(
                "{} {}{}\n",
                p.id,
                p.version,
                if is_active { " (active)" } else { "" }
            ));
            json!({
                "id": p.id, "version": p.version, "sha256": p.sha256,
                "name": p.name, "active": is_active,
            })
        })
        .collect();
    if packages.is_empty() {
        human.push_str("no packages installed\n");
    }
    Ok(Report {
        command: "library.list",
        human,
        json: json!({ "packages": items }),
    })
}

// ---------------------------------------------------------------------------------------------
// Catalog cache
// ---------------------------------------------------------------------------------------------

fn load_cached_catalog(roots: &StorageRoots) -> Result<Option<Value>, CliError> {
    let Some(bytes) = read_bounded(&roots.catalog.join(CATALOG_FILE), 4 * 1024 * 1024)
        .map_err(|_| CliError::validation("cached catalog cannot be read"))?
    else {
        return Ok(None);
    };
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| CliError::validation("cached catalog is not valid JSON"))?;
    Ok(Some(value))
}

fn catalog_entries(catalog: &Value) -> &[Value] {
    catalog
        .get("entries")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Checks the catalog index shape and that every package URL stays on the approved origin.
fn validate_catalog(bytes: &[u8], origin: &ApprovedOrigin) -> Result<Value, CliError> {
    let invalid = |message: &str| {
        CliError::dynamic(
            3,
            "library.catalog-invalid",
            "validation",
            message.to_owned(),
        )
    };
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| invalid("catalog is not valid JSON"))?;
    if value.get("catalog_version").and_then(Value::as_str) != Some("1.0") {
        return Err(invalid("unsupported catalog version"));
    }
    let entries = value
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("catalog has no entries array"))?;
    if entries.len() > MAX_CATALOG_ENTRIES {
        return Err(invalid("catalog has too many entries"));
    }
    for (index, entry) in entries.iter().enumerate() {
        let field = |key: &str| entry.get(key).and_then(Value::as_str);
        let package = entry.get("package");
        let url = package.and_then(|p| p.get("url")).and_then(Value::as_str);
        let digest = package
            .and_then(|p| p.get("sha256"))
            .and_then(Value::as_str);
        let size = package.and_then(|p| p.get("size")).and_then(Value::as_u64);
        let ok = field("id").is_some()
            && field("version").is_some()
            && digest.is_some_and(is_sha256)
            && size.is_some_and(|s| (1..=1_073_741_824).contains(&s))
            && url
                .and_then(|u| CatalogUrl::parse(u).ok())
                .is_some_and(|u| u.origin() == origin);
        if !ok {
            return Err(invalid(&format!(
                "catalog entry {index} is malformed or leaves the approved origin"
            )));
        }
    }
    Ok(value)
}

fn write_catalog(roots: &StorageRoots, bytes: &[u8]) -> Result<(), CliError> {
    package::prepare_roots(roots)?;
    let temp = roots
        .catalog
        .join(format!(".index-{}.tmp", package::unique_suffix()));
    let write = || -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, roots.catalog.join(CATALOG_FILE))
    };
    write().map_err(|error| {
        let _ = fs::remove_file(&temp);
        io_error("cannot store the catalog cache", &error)
    })
}

// ---------------------------------------------------------------------------------------------
// search
// ---------------------------------------------------------------------------------------------

fn matches_terms(terms: &[String], fields: &[&str]) -> bool {
    let haystack = fields.join("\n").to_lowercase();
    terms.iter().all(|term| haystack.contains(term))
}

/// `library search`: installed packages and the cached catalog only. Never touches the network.
pub fn search(roots: &StorageRoots, terms: &[String]) -> Result<Report, CliError> {
    let terms: Vec<String> = terms
        .iter()
        .map(|t| t.to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if terms.is_empty() {
        return Err(CliError::usage("search needs at least one term"));
    }
    let packages = installed(roots)?;
    let mut results = Vec::new();
    let mut human = String::new();
    for p in &packages {
        let mut fields: Vec<&str> = vec![&p.id];
        fields.extend(p.name.as_deref());
        fields.extend(p.summary.as_deref());
        fields.extend(p.tags.iter().map(String::as_str));
        fields.extend(p.authors.iter().map(String::as_str));
        if matches_terms(&terms, &fields) {
            human.push_str(&format!("installed  {} {}\n", p.id, p.version));
            results.push(json!({
                "source": "installed", "id": p.id, "version": p.version, "name": p.name,
            }));
        }
    }
    let catalog = load_cached_catalog(roots)?;
    if let Some(catalog) = &catalog {
        for entry in catalog_entries(catalog) {
            let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or("");
            let tags: Vec<&str> = entry
                .get("tags")
                .and_then(Value::as_array)
                .map(|t| t.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let authors: Vec<&str> = entry
                .get("authors")
                .and_then(Value::as_array)
                .map(|t| t.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let mut fields = vec![text("id"), text("name"), text("summary")];
            fields.extend(tags);
            fields.extend(authors);
            if matches_terms(&terms, &fields) {
                let is_installed = packages
                    .iter()
                    .any(|p| p.id == text("id") && p.version == text("version"));
                human.push_str(&format!(
                    "catalog    {} {}\n",
                    clip(text("id")),
                    clip(text("version"))
                ));
                results.push(json!({
                    "source": "catalog", "id": clip(text("id")), "version": clip(text("version")),
                    "name": clip(text("name")), "installed": is_installed,
                }));
            }
        }
    }
    if results.is_empty() {
        human.push_str("no matches\n");
    }
    Ok(Report {
        command: "library.search",
        human,
        json: json!({
            "results": results,
            "catalog_cached": catalog.is_some(),
            "network": false,
        }),
    })
}

// ---------------------------------------------------------------------------------------------
// refresh / download
// ---------------------------------------------------------------------------------------------

/// Applies the opt-in gates in order and returns the approved origin. Nothing has touched the
/// network when this returns, whether it succeeds or fails.
fn gate(request: &NetworkRequest) -> Result<ApprovedOrigin, CliError> {
    if request.offline {
        return Err(CliError::dynamic(
            4,
            "library.offline",
            "capability",
            "network operations are disabled by --offline; no request was made",
        ));
    }
    if !request.allow_network {
        return Err(CliError::permission(
            "this operation uses the network; re-run with --allow-network and --catalog-origin",
        ));
    }
    let origin = request
        .origin
        .as_deref()
        .ok_or_else(|| CliError::usage("--catalog-origin is required for network operations"))?;
    ApprovedOrigin::parse(origin).map_err(catalog_error)
}

fn enable_client<T: CatalogTransport>(
    origin: ApprovedOrigin,
    transport: Option<T>,
) -> Result<CatalogClient<T>, CliError> {
    let transport = transport.ok_or_else(|| {
        CliError::dynamic(
            4,
            "library.transport-unavailable",
            "capability",
            "this build has no HTTPS catalog transport; no request was made",
        )
    })?;
    let policy =
        CatalogPolicy::new(vec![origin], CatalogLimits::default()).map_err(catalog_error)?;
    // The explicit --allow-network flag on this invocation is the user action that
    // acknowledges the disclosure; package data has no path to this call.
    let ack = policy.disclosure().acknowledge(UserAction::from_ui_input());
    CatalogClient::enable(policy, &ack, transport).map_err(catalog_error)
}

/// `library catalog refresh`: explicit network operation.
pub fn refresh<T: CatalogTransport>(
    roots: &StorageRoots,
    request: &NetworkRequest,
    transport: Option<T>,
    token: &CancellationToken,
) -> Result<Report, CliError> {
    let origin = gate(request)?;
    let mut client = enable_client(origin.clone(), transport)?;
    if token.is_cancelled() {
        return Err(CliError::cancelled("operation cancelled"));
    }
    let bytes = client
        .fetch(
            &CatalogRequest::RefreshIndex,
            UserAction::from_ui_input(),
            &CancelFlag::new(),
        )
        .map_err(catalog_error)?;
    let catalog = validate_catalog(&bytes, &origin)?;
    write_catalog(roots, &bytes)?;
    let count = catalog_entries(&catalog).len();
    Ok(Report {
        command: "library.catalog.refresh",
        human: format!("catalog refreshed: {count} entries\n"),
        json: json!({ "entries": count, "origin": origin.to_origin_string() }),
    })
}

/// `library download`: explicit, verified download of a cached-catalog entry. The package is
/// validated and installed inactive; it is never applied.
pub fn download<T: CatalogTransport>(
    roots: &StorageRoots,
    id: &str,
    version: &str,
    request: &NetworkRequest,
    transport: Option<T>,
    token: &CancellationToken,
) -> Result<Report, CliError> {
    let origin = gate(request)?;
    let package_id = PackageId::parse(id).map_err(catalog_error)?;
    let catalog = load_cached_catalog(roots)?.ok_or_else(|| {
        CliError::dynamic(
            3,
            "library.catalog-not-cached",
            "validation",
            "no cached catalog; run `library catalog refresh` first",
        )
    })?;
    let entry = catalog_entries(&catalog)
        .iter()
        .find(|e| {
            e.get("id").and_then(Value::as_str) == Some(id)
                && e.get("version").and_then(Value::as_str) == Some(version)
        })
        .ok_or_else(|| {
            CliError::dynamic(
                3,
                "library.not-in-catalog",
                "validation",
                "package version is not in the cached catalog",
            )
        })?;
    let package = entry.get("package");
    let expected_sha = package
        .and_then(|p| p.get("sha256"))
        .and_then(Value::as_str)
        .filter(|d| is_sha256(d))
        .ok_or_else(|| CliError::validation("cached catalog entry has no valid digest"))?
        .to_owned();
    let expected_size = package
        .and_then(|p| p.get("size"))
        .and_then(Value::as_u64)
        .ok_or_else(|| CliError::validation("cached catalog entry has no valid size"))?;

    // Already installed with the cataloged digest: nothing to fetch.
    let storage = Storage::new(roots.clone());
    let registry = storage
        .load_registry()
        .map_err(|error| storage_error(&error))?;
    if let Some(existing) = registry.packages.get(id)
        && existing.package_version == version
        && existing.sha256 == expected_sha
    {
        return Ok(Report {
            command: "library.download",
            human: format!("already installed: {} {}\n", clip(id), clip(version)),
            json: json!({ "id": id, "version": version, "downloaded": false, "installed": true, "applied": false }),
        });
    }

    let mut client = enable_client(origin, transport)?;
    if token.is_cancelled() {
        return Err(CliError::cancelled("operation cancelled"));
    }
    let bytes = client
        .fetch(
            &CatalogRequest::DownloadPackage(package_id),
            UserAction::from_ui_input(),
            &CancelFlag::new(),
        )
        .map_err(catalog_error)?;
    if bytes.len() as u64 != expected_size {
        return Err(CliError::integrity(
            "library.download-size",
            "downloaded size does not match the catalog; nothing was installed",
        ));
    }
    let actual = package::hex_digest(&Sha256::digest(&bytes));
    if actual != expected_sha {
        return Err(CliError::integrity(
            "library.download-digest",
            "downloaded SHA-256 does not match the catalog; nothing was installed",
        ));
    }

    package::prepare_roots(roots)?;
    let temp = roots
        .staging
        .join(format!("download-{}.asciiwall", package::unique_suffix()));
    let write = || -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()
    };
    write().map_err(|error| io_error("cannot stage the downloaded package", &error))?;
    let outcome = (|| {
        let (validated, plan, mut file) = package::validate_archive(&temp, token)?;
        if validated.manifest.id != id || validated.manifest.version != version {
            return Err(CliError::integrity(
                "library.download-identity",
                "package identity differs from the catalog entry; nothing was installed",
            ));
        }
        package::install_validated(roots, &validated, &plan, &mut file, &actual, token)
    })();
    let _ = fs::remove_file(&temp);
    let mut report = outcome?;
    report.command = "library.download";
    report.json["downloaded"] = json!(true);
    report.human = format!(
        "downloaded and installed {} {} (not applied)\n",
        clip(id),
        clip(version)
    );
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// remove
// ---------------------------------------------------------------------------------------------

/// `library remove`: removes a managed package after active-reference and dependency checks.
pub fn remove(roots: &StorageRoots, id: &str, version: &str) -> Result<Report, CliError> {
    let storage = Storage::new(roots.clone());
    let registry = storage
        .load_registry()
        .map_err(|error| storage_error(&error))?;
    let entry = match registry.packages.get(id) {
        Some(entry) if entry.package_version == version => entry.clone(),
        _ => {
            return Err(CliError::dynamic(
                3,
                "library.not-installed",
                "validation",
                "that package version is not installed",
            ));
        }
    };
    if active_references(roots)?
        .iter()
        .any(|(active_id, active_version)| active_id == id && active_version == version)
    {
        return Err(CliError::conflict(
            "library.active-reference",
            "package is referenced by an active wallpaper assignment; change the assignment first",
        ));
    }
    if let Some(dependent) = installed(roots)?.into_iter().find(|p| {
        p.id != id
            && p.provenance_base
                .as_ref()
                .is_some_and(|(b, v)| b == id && v == version)
    }) {
        return Err(CliError::conflict(
            "library.dependency",
            format!(
                "installed package {} derives from this package",
                clip(&dependent.id)
            ),
        ));
    }

    package::prepare_roots(roots)?;
    let tree = installed_tree(roots, &entry.relative_path);
    let trash = roots
        .staging
        .join(format!("removed-{}", package::unique_suffix()));
    match fs::rename(&tree, &trash) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error("cannot remove the package directory", &error)),
    }
    let key = id.to_owned();
    if let Err(error) = storage.update_registry(|registry| {
        registry.packages.remove(&key);
    }) {
        let _ = fs::rename(&trash, &tree);
        return Err(storage_error(&error));
    }
    let _ = fs::remove_dir_all(&trash);
    if let Some(parent) = tree.parent() {
        let _ = fs::remove_dir(parent);
    }
    Ok(Report {
        command: "library.remove",
        human: format!("removed {} {}\n", clip(id), clip(version)),
        json: json!({ "id": id, "version": version, "removed": true }),
    })
}
