//! Package subcommands (CLI-004): inspect, validate, pack, import and export.
//!
//! These functions are the single package service: the same validator and install store are
//! meant to back every front end, so a UI importer and `asciiwall package` return the same
//! results. Nothing here activates, applies, executes or fetches package content: `inspect`
//! reads metadata only, `validate` performs static checks without network access, and a
//! successful `import` installs an immutable tree that is never applied.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use ascii_core::CancellationToken;
use ascii_library::{InstallOptions, Library, LibraryImportError};
use ascii_package::{
    ArchiveError, ArchiveErrorCode, ArchivePlan, AssetInventory, CompressionMethod, EntryKind,
    ErrorKind, InspectedEntry, InventoryEntry, MANIFEST_PATH, MAX_ARCHIVE_BYTES,
    MAX_ARCHIVE_ENTRIES, MAX_ASSET_BYTES, MAX_FONT_BYTES, MAX_MANIFEST_BYTES, MAX_PREVIEW_BYTES,
    MAX_SCENE_BYTES, Manifest, Source, inspect_archive, sniff_forbidden_content, validate_graph,
    validate_manifest, validate_portable_path, validate_scene, validate_scene_source_refs,
};
use ascii_package::{
    CancelToken, ImportDisposition, ImportError, ImportErrorCode, ImportOptions, LibraryRoot,
    RECEIPT_FILE,
};
use ascii_runtime::storage::{StorageError, StorageRoots};
use flate2::{Crc, read::DeflateDecoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::diagnostic::CliError;
use crate::output::{PublishError, publish_file};

/// Descriptor name accepted by `package pack` (computed inventory may be omitted from it).
pub const SOURCE_DESCRIPTOR: &str = "manifest.source.json";
const CHUNK: usize = 64 * 1024;

/// A rendered command result: JSON payload plus human text.
#[derive(Debug)]
pub struct Report {
    pub command: &'static str,
    pub human: String,
    pub json: Value,
}

// ---------------------------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------------------------

/// Maps a stable archive failure onto the CLI taxonomy without reinterpreting it.
pub fn archive_error(error: ArchiveError) -> CliError {
    use ArchiveErrorCode as C;
    let exit_resource = matches!(
        error.code,
        C::ArchiveTooLarge | C::TooManyEntries | C::ExpandedTooLarge | C::EntryTooLarge
    );
    let message = format!(
        "{} at {}: {}",
        error.code.as_str(),
        error.location,
        error.message
    );
    match error.code {
        C::Io => CliError::dynamic(8, error.code.as_str(), "io", message),
        _ if exit_resource => CliError::dynamic(11, error.code.as_str(), "resource-limit", message),
        _ => CliError::dynamic(3, error.code.as_str(), "validation", message),
    }
}

fn manifest_error(error: ascii_package::Error) -> CliError {
    let message = format!("{}: {}", error.location, error.message);
    match error.kind {
        ErrorKind::TooLarge => {
            CliError::dynamic(11, "package.too-large", "resource-limit", message)
        }
        ErrorKind::UnsupportedFormat => {
            CliError::dynamic(3, "package.unsupported-format", "validation", message)
        }
        ErrorKind::UnsupportedSceneVersion => CliError::dynamic(
            3,
            "package.unsupported-scene-version",
            "validation",
            message,
        ),
        ErrorKind::Structural => CliError::dynamic(3, "package.structural", "validation", message),
        ErrorKind::SchemaDefinition => {
            CliError::dynamic(15, "package.schema-definition", "internal", message)
        }
        ErrorKind::InventoryMismatch => {
            CliError::dynamic(13, "package.inventory-mismatch", "integrity", message)
        }
        ErrorKind::Semantic => CliError::dynamic(3, "package.semantic", "validation", message),
    }
}

fn io_error(context: &'static str, error: &io::Error) -> CliError {
    if error.kind() == io::ErrorKind::PermissionDenied {
        CliError::dynamic(5, "cli.permission-denied", "permission", context)
    } else {
        CliError::dynamic(8, "cli.io", "io", context)
    }
}

fn storage_error(error: &StorageError) -> CliError {
    CliError::dynamic(
        8,
        "library.storage",
        "io",
        format!("local library storage failed: {error}"),
    )
}

fn check_cancel(token: &CancellationToken) -> Result<(), CliError> {
    if token.is_cancelled() {
        Err(CliError::cancelled("operation cancelled"))
    } else {
        Ok(())
    }
}

pub(crate) fn publish_error(error: PublishError) -> CliError {
    match error {
        PublishError::Cancelled => CliError::cancelled("operation cancelled before publication"),
        PublishError::DestinationExists => {
            CliError::usage("output already exists; use --overwrite to replace it")
        }
        PublishError::NoClobberUnsupported => {
            CliError::io("destination filesystem does not support atomic no-clobber publication")
        }
        PublishError::Io(error) => io_error("cannot write package output", &error),
    }
}

// ---------------------------------------------------------------------------------------------
// Storage roots
// ---------------------------------------------------------------------------------------------

const APP_ID: &str = "asciiwall";

/// Resolves local storage roots, from `--data-root` when given, else the platform directories.
pub fn resolve_roots(data_root: Option<&Path>) -> Result<StorageRoots, CliError> {
    match data_root {
        Some(root) => Ok(StorageRoots {
            config: root.join("config"),
            data: root.join("data"),
            library: root.join("library"),
            projects: root.join("projects"),
            catalog: root.join("catalog"),
            cache: root.join("cache"),
            staging: root.join("staging"),
            logs: root.join("logs"),
            runtime: root.join("runtime"),
        }),
        None => {
            let inputs = ascii_runtime::storage::DirectoryInputs::current()
                .map_err(|_| CliError::io("cannot determine local application directories"))?;
            StorageRoots::resolve(APP_ID, &inputs).map_err(|error| storage_error(&error))
        }
    }
}

pub(crate) fn prepare_roots(roots: &StorageRoots) -> Result<(), CliError> {
    roots.create_all().map_err(|error| storage_error(&error))
}

// ---------------------------------------------------------------------------------------------
// Archive streaming
// ---------------------------------------------------------------------------------------------

fn open_archive(path: &Path) -> Result<(File, ArchivePlan), CliError> {
    let metadata =
        fs::metadata(path).map_err(|error| io_error("cannot read package archive", &error))?;
    if !metadata.is_file() {
        return Err(CliError::validation(
            "package archive must be a regular file",
        ));
    }
    let mut file =
        File::open(path).map_err(|error| io_error("cannot open package archive", &error))?;
    let plan = inspect_archive(&mut file).map_err(archive_error)?;
    Ok((file, plan))
}

/// Streams one inspected entry through `sink`, enforcing actual-output size, CRC and the
/// nested-archive/executable sniff that inspection could only apply to Stored data.
fn stream_entry(
    file: &mut File,
    entry: &InspectedEntry,
    token: &CancellationToken,
    mut sink: impl FnMut(&[u8]) -> Result<(), CliError>,
) -> Result<(), CliError> {
    file.seek(SeekFrom::Start(entry.data_offset))
        .map_err(|error| io_error("cannot read package archive", &error))?;
    let raw = Read::take(&mut *file, entry.compressed_size);
    let mut reader: Box<dyn Read + '_> = match entry.method {
        CompressionMethod::Store => Box::new(raw),
        CompressionMethod::Deflate => Box::new(DeflateDecoder::new(raw)),
    };
    let mut crc = Crc::new();
    let mut total = 0u64;
    let mut buffer = vec![0u8; CHUNK];
    let mismatch = |what: &str| {
        CliError::dynamic(
            13,
            "package.entry-mismatch",
            "integrity",
            format!("{}: {what}", sanitize(&entry.path)),
        )
    };
    loop {
        check_cancel(token)?;
        let read = reader
            .read(&mut buffer)
            .map_err(|_| mismatch("entry data is corrupt or truncated"))?;
        if read == 0 {
            break;
        }
        if total == 0
            && let Some(code) = sniff_forbidden_content(&buffer[..read.min(8)])
        {
            return Err(CliError::dynamic(
                3,
                code.as_str(),
                "validation",
                format!(
                    "{}: entry content is a nested archive or executable",
                    sanitize(&entry.path)
                ),
            ));
        }
        total += read as u64;
        if total > entry.uncompressed_size {
            return Err(mismatch("entry output exceeds its declared size"));
        }
        crc.update(&buffer[..read]);
        sink(&buffer[..read])?;
    }
    if total != entry.uncompressed_size {
        return Err(mismatch("entry output is shorter than its declared size"));
    }
    if crc.sum() != entry.crc32 {
        return Err(mismatch("entry CRC does not match its contents"));
    }
    Ok(())
}

fn sanitize(text: &str) -> String {
    text.chars()
        .take(80)
        .map(|c| if c.is_ascii_graphic() { c } else { '?' })
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub(crate) fn hex_digest(bytes: &[u8]) -> String {
    hex(bytes)
}

fn file_sha256(file: &mut File, token: &CancellationToken) -> Result<String, CliError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|error| io_error("cannot read package archive", &error))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; CHUNK];
    loop {
        check_cancel(token)?;
        let read = file
            .read(&mut buffer)
            .map_err(|error| io_error("cannot read package archive", &error))?;
        if read == 0 {
            return Ok(hex(&hasher.finalize()));
        }
        hasher.update(&buffer[..read]);
    }
}

fn manifest_entry(plan: &ArchivePlan) -> Result<&InspectedEntry, CliError> {
    plan.entries
        .iter()
        .find(|entry| entry.path == MANIFEST_PATH && entry.kind == EntryKind::File)
        .ok_or_else(|| {
            CliError::dynamic(
                3,
                "archive.missing_manifest",
                "validation",
                "manifest.json is missing",
            )
        })
}

fn read_manifest_bytes(
    file: &mut File,
    plan: &ArchivePlan,
    token: &CancellationToken,
) -> Result<Vec<u8>, CliError> {
    let entry = manifest_entry(plan)?;
    let mut bytes = Vec::new();
    stream_entry(file, entry, token, |chunk| {
        if bytes.len() + chunk.len() > MAX_MANIFEST_BYTES {
            return Err(CliError::resource("manifest exceeds its size limit"));
        }
        bytes.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(bytes)
}

// ---------------------------------------------------------------------------------------------
// Shared validator
// ---------------------------------------------------------------------------------------------

/// A package that passed full static validation.
#[derive(Debug)]
pub struct ValidatedPackage {
    pub manifest: Manifest,
    pub inventory: AssetInventory,
}

/// Full static validation of manifest, declared inventory and (for scene packages) the scene
/// graph. Performs no network access, follows no URLs from metadata and executes no hooks.
/// Unsupported schema versions are returned as such, never reinterpreted.
pub fn validate_parts(
    manifest_bytes: &[u8],
    inventory: AssetInventory,
    scene_bytes: Option<&[u8]>,
) -> Result<ValidatedPackage, CliError> {
    let validated = validate_manifest(manifest_bytes, &inventory).map_err(manifest_error)?;
    let manifest = validated.manifest;
    if let Source::Scene { path } = &manifest.source {
        let bytes = scene_bytes.ok_or_else(|| {
            CliError::dynamic(
                13,
                "package.inventory-mismatch",
                "integrity",
                format!("scene source {} is missing", sanitize(path)),
            )
        })?;
        let scene = validate_scene(bytes).map_err(manifest_error)?;
        validate_graph(&scene).map_err(|error| {
            CliError::dynamic(3, "package.scene-graph", "validation", error.to_string())
        })?;
        validate_scene_source_refs(&scene, &manifest).map_err(|error| {
            CliError::dynamic(3, "package.scene-source", "validation", error.to_string())
        })?;
    }
    Ok(ValidatedPackage {
        manifest,
        inventory,
    })
}

fn source_scene_path(manifest_bytes: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(manifest_bytes).ok()?;
    let source = value.get("source")?;
    (source.get("kind")?.as_str()? == "scene")
        .then(|| source.get("path")?.as_str().map(str::to_owned))
        .flatten()
}

/// Result of streaming every entry of an inspected archive once.
struct Examined {
    manifest_bytes: Vec<u8>,
    inventory: AssetInventory,
    scene_bytes: Option<Vec<u8>>,
}

fn examine(
    file: &mut File,
    plan: &ArchivePlan,
    token: &CancellationToken,
) -> Result<Examined, CliError> {
    let manifest_bytes = read_manifest_bytes(file, plan, token)?;
    let scene_path = source_scene_path(&manifest_bytes);
    let mut inventory = AssetInventory::default();
    let mut scene_bytes = None;
    for entry in &plan.entries {
        match entry.kind {
            EntryKind::Directory => {
                inventory.directories.insert(entry.path.clone());
            }
            EntryKind::File if entry.path == MANIFEST_PATH => {}
            EntryKind::File => {
                let capture = scene_path.as_deref() == Some(entry.path.as_str())
                    && entry.uncompressed_size <= MAX_SCENE_BYTES as u64;
                let mut hasher = Sha256::new();
                let mut captured = Vec::new();
                stream_entry(file, entry, token, |chunk| {
                    hasher.update(chunk);
                    if capture {
                        captured.extend_from_slice(chunk);
                    }
                    Ok(())
                })?;
                if capture {
                    scene_bytes = Some(captured);
                }
                inventory.assets.insert(
                    entry.path.clone(),
                    InventoryEntry {
                        size: entry.uncompressed_size,
                        sha256: hex(&hasher.finalize()),
                    },
                );
            }
        }
    }
    Ok(Examined {
        manifest_bytes,
        inventory,
        scene_bytes,
    })
}

/// Validates an archive on disk with the shared validator; the UI importer calls this same path.
pub fn validate_archive(
    path: &Path,
    token: &CancellationToken,
) -> Result<(ValidatedPackage, ArchivePlan, File), CliError> {
    let (mut file, plan) = open_archive(path)?;
    let examined = examine(&mut file, &plan, token)?;
    let package = validate_parts(
        &examined.manifest_bytes,
        examined.inventory,
        examined.scene_bytes.as_deref(),
    )?;
    Ok((package, plan, file))
}

// ---------------------------------------------------------------------------------------------
// inspect / validate
// ---------------------------------------------------------------------------------------------

fn clip(text: &str) -> String {
    text.chars().take(200).collect()
}

fn lenient_text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(clip)
}

/// Bounded metadata inspection. Reads only the central directory and `manifest.json`; extracts,
/// decodes and activates nothing, and the reported metadata is unverified.
pub fn inspect(path: &Path, token: &CancellationToken) -> Result<Report, CliError> {
    let (mut file, plan) = open_archive(path)?;
    let manifest_bytes = read_manifest_bytes(&mut file, &plan, token)?;
    let document: Value = serde_json::from_slice(&manifest_bytes).map_err(|_| {
        CliError::dynamic(
            3,
            "package.structural",
            "validation",
            "manifest.json is not valid JSON",
        )
    })?;
    let files = plan
        .entries
        .iter()
        .filter(|e| e.kind == EntryKind::File)
        .count();
    let authors: Vec<String> = document
        .get("authors")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|a| a.get("name").and_then(Value::as_str).map(clip))
                .take(16)
                .collect()
        })
        .unwrap_or_default();
    let tags: Vec<String> = document
        .get("tags")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(clip)
                .take(16)
                .collect()
        })
        .unwrap_or_default();
    let source_kind = document
        .get("source")
        .and_then(|s| s.get("kind"))
        .and_then(Value::as_str)
        .map(clip);
    let metadata = json!({
        "format": lenient_text(&document, "format"),
        "format_version": lenient_text(&document, "format_version"),
        "id": lenient_text(&document, "id"),
        "version": lenient_text(&document, "version"),
        "name": lenient_text(&document, "name"),
        "summary": lenient_text(&document, "summary"),
        "license": lenient_text(&document, "license"),
        "authors": authors,
        "tags": tags,
        "source_kind": source_kind,
    });
    let human = format!(
        "{} {} ({})\nlicense: {}\nentries: {} ({} files), expanded {} bytes\nunverified metadata; not validated, not activated\n",
        metadata["name"].as_str().unwrap_or("?"),
        metadata["version"].as_str().unwrap_or("?"),
        metadata["id"].as_str().unwrap_or("?"),
        metadata["license"].as_str().unwrap_or("?"),
        plan.entries.len(),
        files,
        plan.declared_expanded_bytes,
    );
    Ok(Report {
        command: "package.inspect",
        human,
        json: json!({
            "archive": {
                "bytes": plan.archive_len,
                "entries": plan.entries.len(),
                "files": files,
                "declared_expanded_bytes": plan.declared_expanded_bytes,
            },
            "manifest": metadata,
            "validated": false,
            "activated": false,
            "network": false,
        }),
    })
}

/// Full static validation without network access.
pub fn validate(path: &Path, token: &CancellationToken) -> Result<Report, CliError> {
    let (package, plan, _file) = validate_archive(path, token)?;
    Ok(validation_report("package.validate", &package, &plan))
}

fn validation_report(
    command: &'static str,
    package: &ValidatedPackage,
    plan: &ArchivePlan,
) -> Report {
    let manifest = &package.manifest;
    Report {
        command,
        human: format!(
            "valid: {} {} ({} assets)\n",
            clip(&manifest.id),
            clip(&manifest.version),
            manifest.assets.len()
        ),
        json: json!({
            "valid": true,
            "id": manifest.id,
            "version": manifest.version,
            "assets": manifest.assets.len(),
            "entries": plan.entries.len(),
            "network": false,
            "activated": false,
        }),
    }
}

// ---------------------------------------------------------------------------------------------
// pack
// ---------------------------------------------------------------------------------------------

struct SourceFile {
    path: PathBuf,
    size: u64,
    sha256: String,
    crc32: u32,
}

fn walk_source(
    skip_top_level: Option<&str>,
    dir: &Path,
    prefix: &str,
    depth: usize,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), CliError> {
    if depth > ascii_package::MAX_PATH_COMPONENTS {
        return Err(CliError::dynamic(
            3,
            "archive.invalid_path",
            "validation",
            "source tree is too deep",
        ));
    }
    let entries = fs::read_dir(dir)
        .map_err(|error| io_error("cannot read package source directory", &error))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| io_error("cannot read package source directory", &error))?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| {
            CliError::dynamic(
                3,
                "archive.invalid_path",
                "validation",
                "source path is not valid text",
            )
        })?;
        if prefix.is_empty() && skip_top_level == Some(name) {
            continue;
        }
        let relative = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let file_type = entry
            .file_type()
            .map_err(|error| io_error("cannot read package source directory", &error))?;
        if file_type.is_symlink() {
            return Err(CliError::dynamic(
                3,
                "archive.link",
                "validation",
                format!("{}: links are not packable", sanitize(&relative)),
            ));
        }
        if file_type.is_dir() {
            walk_source(None, &entry.path(), &relative, depth + 1, out)?;
        } else if file_type.is_file() {
            if validate_portable_path(relative.as_bytes()).is_err() {
                return Err(CliError::dynamic(
                    3,
                    "archive.invalid_path",
                    "validation",
                    format!("{}: path is not portable", sanitize(&relative)),
                ));
            }
            out.insert(relative, entry.path());
        } else {
            return Err(CliError::dynamic(
                3,
                "archive.special_file",
                "validation",
                format!("{}: special files are not packable", sanitize(&relative)),
            ));
        }
    }
    Ok(())
}

fn size_cap(path: &str) -> u64 {
    if path.starts_with("fonts/") {
        MAX_FONT_BYTES
    } else if path.starts_with("previews/") {
        MAX_PREVIEW_BYTES
    } else {
        MAX_ASSET_BYTES
    }
}

fn hash_source(
    path: &Path,
    relative: &str,
    capture_limit: Option<usize>,
    token: &CancellationToken,
) -> Result<(SourceFile, Option<Vec<u8>>), CliError> {
    let mut file =
        File::open(path).map_err(|error| io_error("cannot read package source file", &error))?;
    let mut hasher = Sha256::new();
    let mut crc = Crc::new();
    let mut size = 0u64;
    let mut captured = capture_limit.map(|_| Vec::new());
    let mut buffer = vec![0u8; CHUNK];
    let cap = size_cap(relative);
    loop {
        check_cancel(token)?;
        let read = file
            .read(&mut buffer)
            .map_err(|error| io_error("cannot read package source file", &error))?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > cap {
            return Err(CliError::dynamic(
                11,
                "archive.entry_too_large",
                "resource-limit",
                format!("{}: file exceeds its size limit", sanitize(relative)),
            ));
        }
        hasher.update(&buffer[..read]);
        crc.update(&buffer[..read]);
        if let (Some(bytes), Some(limit)) = (captured.as_mut(), capture_limit) {
            if bytes.len() + read > limit {
                return Err(CliError::resource("scene source exceeds its size limit"));
            }
            bytes.extend_from_slice(&buffer[..read]);
        }
    }
    Ok((
        SourceFile {
            path: path.to_owned(),
            size,
            sha256: hex(&hasher.finalize()),
            crc32: crc.sum(),
        },
        captured,
    ))
}

fn media_type_for(path: &str) -> Option<&'static str> {
    Some(match path.rsplit_once('.')?.1 {
        "json" => "application/json",
        "txt" => "text/plain",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webm" => "video/webm",
        "ttf" => "font/ttf",
        "ascii-clip" => "application/vnd.asciiwall.ascii-clip",
        _ => return None,
    })
}

fn descriptor_error(location: &str, message: &str) -> CliError {
    CliError::dynamic(
        3,
        "package.descriptor",
        "validation",
        format!("{location}: {message}"),
    )
}

/// Pack options.
pub struct PackOptions<'a> {
    pub source: &'a Path,
    pub output: &'a Path,
    pub overwrite: bool,
    /// When set, descriptor assets must already carry correct sizes/hashes (export of an
    /// installed tree): a mismatch is an integrity failure instead of being recomputed. The
    /// importer's receipt file in an installed tree is library metadata and is not packed.
    pub verify_declared: bool,
}

struct Packed {
    manifest_bytes: Vec<u8>,
    files: BTreeMap<String, SourceFile>,
    validated: ValidatedPackage,
}

fn prepare_pack(options: &PackOptions<'_>, token: &CancellationToken) -> Result<Packed, CliError> {
    let metadata = fs::symlink_metadata(options.source)
        .map_err(|error| io_error("cannot read package source directory", &error))?;
    if !metadata.is_dir() {
        return Err(CliError::validation("package source must be a directory"));
    }
    let mut paths = BTreeMap::new();
    let skip = options.verify_declared.then_some(RECEIPT_FILE);
    walk_source(skip, options.source, "", 1, &mut paths)?;
    let has_source_descriptor = paths.remove(SOURCE_DESCRIPTOR);
    let has_manifest = paths.remove(MANIFEST_PATH);
    let descriptor_path = match (has_source_descriptor, has_manifest) {
        (Some(_), Some(_)) => {
            return Err(descriptor_error(
                "$",
                "both manifest.source.json and manifest.json exist; keep exactly one",
            ));
        }
        (Some(path), None) | (None, Some(path)) => path,
        (None, None) => {
            return Err(descriptor_error(
                "$",
                "source directory needs manifest.source.json (or manifest.json)",
            ));
        }
    };
    if paths.len() + 1 > MAX_ARCHIVE_ENTRIES {
        return Err(CliError::dynamic(
            11,
            "archive.too_many_entries",
            "resource-limit",
            "source tree exceeds the package entry limit",
        ));
    }
    let descriptor_bytes = {
        let mut bytes = Vec::new();
        File::open(&descriptor_path)
            .and_then(|f| {
                f.take(MAX_MANIFEST_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
            })
            .map_err(|error| io_error("cannot read package descriptor", &error))?;
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(CliError::resource(
                "package descriptor exceeds the manifest size limit",
            ));
        }
        bytes
    };
    let mut descriptor: Value = serde_json::from_slice(&descriptor_bytes)
        .map_err(|_| descriptor_error("$", "descriptor is not valid JSON"))?;
    let object = descriptor
        .as_object_mut()
        .ok_or_else(|| descriptor_error("$", "descriptor must be a JSON object"))?;

    let scene_path = object
        .get("source")
        .and_then(|s| (s.get("kind")?.as_str()? == "scene").then(|| s.get("path")?.as_str()))
        .flatten()
        .map(str::to_owned);

    // Hash every packed file once; capture the scene source for graph validation.
    let mut files = BTreeMap::new();
    let mut scene_bytes = None;
    for (relative, path) in &paths {
        let capture = (scene_path.as_deref() == Some(relative.as_str())).then_some(MAX_SCENE_BYTES);
        let (source, captured) = hash_source(path, relative, capture, token)?;
        if captured.is_some() {
            scene_bytes = captured;
        }
        files.insert(relative.clone(), source);
    }

    // Complete the inventory with real sizes and hashes.
    let declared = object.get("assets").cloned();
    let license = object
        .get("license")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let assets: Vec<Value> = match declared {
        Some(Value::Array(list)) => {
            let mut completed = Vec::with_capacity(list.len());
            for (index, mut asset) in list.into_iter().enumerate() {
                let location = format!("$.assets[{index}]");
                let entry = asset
                    .as_object_mut()
                    .ok_or_else(|| descriptor_error(&location, "asset must be an object"))?;
                let path = entry
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| descriptor_error(&location, "asset needs a path"))?
                    .to_owned();
                let source = files.get(&path).ok_or_else(|| {
                    CliError::dynamic(
                        3,
                        "package.missing-asset",
                        "validation",
                        format!(
                            "{location}: declared asset {} is not in the source directory",
                            sanitize(&path)
                        ),
                    )
                })?;
                if options.verify_declared
                    && (entry.get("size").and_then(Value::as_u64) != Some(source.size)
                        || entry.get("sha256").and_then(Value::as_str)
                            != Some(source.sha256.as_str()))
                {
                    return Err(CliError::dynamic(
                        13,
                        "package.integrity",
                        "integrity",
                        format!(
                            "{}: installed file differs from its declared size or digest",
                            sanitize(&path)
                        ),
                    ));
                }
                entry.insert("size".into(), json!(source.size));
                entry.insert("sha256".into(), json!(source.sha256));
                completed.push(asset);
            }
            completed
        }
        Some(_) => return Err(descriptor_error("$.assets", "assets must be an array")),
        None => {
            let license = license.ok_or_else(|| {
                descriptor_error("$.license", "a license is required to derive the inventory")
            })?;
            let mut list = Vec::with_capacity(files.len());
            for (path, source) in &files {
                let media_type = media_type_for(path).ok_or_else(|| {
                    descriptor_error(
                        "$.assets",
                        &format!(
                            "{}: no permitted media type for this extension",
                            sanitize(path)
                        ),
                    )
                })?;
                list.push(json!({
                    "path": path,
                    "media_type": media_type,
                    "sha256": source.sha256,
                    "size": source.size,
                    "license": license,
                }));
            }
            list
        }
    };
    object.insert("assets".into(), Value::Array(assets));
    let mut manifest_bytes = serde_json::to_vec_pretty(&descriptor).map_err(|_| {
        CliError::dynamic(
            15,
            "cli.internal",
            "internal",
            "manifest serialization failed",
        )
    })?;
    manifest_bytes.push(b'\n');

    let inventory = AssetInventory {
        assets: files
            .iter()
            .map(|(path, f)| {
                (
                    path.clone(),
                    InventoryEntry {
                        size: f.size,
                        sha256: f.sha256.clone(),
                    },
                )
            })
            .collect(),
        ..AssetInventory::default()
    };
    let validated = validate_parts(&manifest_bytes, inventory, scene_bytes.as_deref())?;
    Ok(Packed {
        manifest_bytes,
        files,
        validated,
    })
}

struct ZipEntry {
    name: String,
    crc32: u32,
    size: u32,
    offset: u32,
}

fn put16(out: &mut impl Write, value: u16) -> io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn put32(out: &mut impl Write, value: u32) -> io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

struct CountingWriter<W: Write> {
    inner: W,
    written: u64,
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let count = self.inner.write(buf)?;
        self.written += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn write_local_header(
    out: &mut CountingWriter<impl Write>,
    name: &str,
    crc32: u32,
    size: u32,
) -> io::Result<()> {
    put32(out, 0x0403_4b50)?;
    put16(out, 20)?;
    put16(out, 0)?;
    put16(out, 0)?;
    put16(out, 0)?;
    put16(out, 0x21)?;
    put32(out, crc32)?;
    put32(out, size)?;
    put32(out, size)?;
    put16(out, name.len() as u16)?;
    put16(out, 0)?;
    out.write_all(name.as_bytes())
}

/// Writes a deterministic Store-only archive: manifest first, then files in path order.
fn write_archive(
    file: &mut File,
    packed: &Packed,
    token: &CancellationToken,
) -> Result<(), CliError> {
    let io_fail = |error: io::Error| io_error("cannot write package archive", &error);
    let mut out = CountingWriter {
        inner: BufWriter::new(file),
        written: 0,
    };
    let mut entries: Vec<ZipEntry> = Vec::new();

    let mut crc = Crc::new();
    crc.update(&packed.manifest_bytes);
    let size = u32::try_from(packed.manifest_bytes.len())
        .map_err(|_| CliError::resource("manifest exceeds the archive size limit"))?;
    entries.push(ZipEntry {
        name: MANIFEST_PATH.into(),
        crc32: crc.sum(),
        size,
        offset: 0,
    });
    write_local_header(&mut out, MANIFEST_PATH, crc.sum(), size).map_err(io_fail)?;
    out.write_all(&packed.manifest_bytes).map_err(io_fail)?;

    let mut buffer = vec![0u8; CHUNK];
    for (relative, source) in &packed.files {
        check_cancel(token)?;
        let size = u32::try_from(source.size)
            .map_err(|_| CliError::resource("file exceeds the archive size limit"))?;
        let offset = u32::try_from(out.written)
            .map_err(|_| CliError::resource("archive exceeds the size limit"))?;
        write_local_header(&mut out, relative, source.crc32, size).map_err(io_fail)?;
        let mut input = File::open(&source.path)
            .map_err(|error| io_error("cannot read package source file", &error))?;
        let mut crc = Crc::new();
        let mut hasher = Sha256::new();
        let mut copied = 0u64;
        loop {
            check_cancel(token)?;
            let read = input
                .read(&mut buffer)
                .map_err(|error| io_error("cannot read package source file", &error))?;
            if read == 0 {
                break;
            }
            crc.update(&buffer[..read]);
            hasher.update(&buffer[..read]);
            copied += read as u64;
            out.write_all(&buffer[..read]).map_err(io_fail)?;
        }
        if copied != source.size
            || crc.sum() != source.crc32
            || hex(&hasher.finalize()) != source.sha256
        {
            return Err(CliError::dynamic(
                13,
                "package.source-changed",
                "integrity",
                format!("{}: file changed while packing", sanitize(relative)),
            ));
        }
        entries.push(ZipEntry {
            name: relative.clone(),
            crc32: source.crc32,
            size,
            offset,
        });
        if out.written > MAX_ARCHIVE_BYTES {
            return Err(CliError::resource("archive exceeds the size limit"));
        }
    }

    let central_offset = u32::try_from(out.written)
        .map_err(|_| CliError::resource("archive exceeds the size limit"))?;
    for entry in &entries {
        let write = |out: &mut CountingWriter<_>| -> io::Result<()> {
            put32(out, 0x0201_4b50)?;
            put16(out, 20)?;
            put16(out, 20)?;
            put16(out, 0)?;
            put16(out, 0)?;
            put16(out, 0)?;
            put16(out, 0x21)?;
            put32(out, entry.crc32)?;
            put32(out, entry.size)?;
            put32(out, entry.size)?;
            put16(out, entry.name.len() as u16)?;
            put16(out, 0)?;
            put16(out, 0)?;
            put16(out, 0)?;
            put16(out, 0)?;
            put32(out, 0)?;
            put32(out, entry.offset)?;
            out.write_all(entry.name.as_bytes())
        };
        write(&mut out).map_err(io_fail)?;
    }
    let central_size = u32::try_from(out.written - u64::from(central_offset))
        .map_err(|_| CliError::resource("archive exceeds the size limit"))?;
    let count = u16::try_from(entries.len()).map_err(|_| CliError::resource("too many entries"))?;
    let tail = |out: &mut CountingWriter<_>| -> io::Result<()> {
        put32(out, 0x0605_4b50)?;
        put16(out, 0)?;
        put16(out, 0)?;
        put16(out, count)?;
        put16(out, count)?;
        put32(out, central_size)?;
        put32(out, central_offset)?;
        put16(out, 0)
    };
    tail(&mut out).map_err(io_fail)?;
    out.flush().map_err(io_fail)
}

/// Builds a package archive from an approved source directory.
///
/// The descriptor may omit the computed inventory; the emitted manifest always carries the
/// real size and SHA-256 of every file, and the result is validated before publication.
pub fn pack(options: &PackOptions<'_>, token: &CancellationToken) -> Result<Report, CliError> {
    let packed = prepare_pack(options, token)?;
    let mut failure: Option<CliError> = None;
    let published = publish_file(options.output, options.overwrite, token, |file| {
        write_archive(file, &packed, token).map_err(|error| {
            failure = Some(error);
            io::Error::other("package write failed")
        })
    });
    if let Some(error) = failure {
        return Err(error);
    }
    published.map_err(publish_error)?;
    let manifest = &packed.validated.manifest;
    Ok(Report {
        command: "package.pack",
        human: format!(
            "packed {} {} ({} assets)\n",
            clip(&manifest.id),
            clip(&manifest.version),
            manifest.assets.len()
        ),
        json: json!({
            "id": manifest.id,
            "version": manifest.version,
            "assets": manifest.assets.iter().map(|a| json!({
                "path": a.path, "size": a.size, "sha256": a.sha256,
            })).collect::<Vec<_>>(),
            "validated": true,
        }),
    })
}

// ---------------------------------------------------------------------------------------------
// import (QA-114: every install goes through `ascii_library::Library::import_archive`)
// ---------------------------------------------------------------------------------------------

pub(crate) fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{}-{nanos:x}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Opens (creating when needed) the managed library under `roots.library`: the one store the
/// CLI, the desktop and `asciiwall reset` share.
pub(crate) fn open_library(roots: &StorageRoots) -> Result<Library, CliError> {
    prepare_roots(roots)?;
    let root = LibraryRoot::open(&roots.library).map_err(|error| import_error(&error))?;
    Library::open(root).map_err(|error| library_error(&error))
}

/// Opens the managed library only when its folder already exists, so read-only commands
/// (`library list`, `library search`) never create local state.
pub(crate) fn open_existing_library(roots: &StorageRoots) -> Result<Option<Library>, CliError> {
    if !roots.library.is_dir() {
        return Ok(None);
    }
    let root = LibraryRoot::open(&roots.library).map_err(|error| import_error(&error))?;
    Library::open(root)
        .map(Some)
        .map_err(|error| library_error(&error))
}

/// Maps a library index failure onto the CLI taxonomy.
pub(crate) fn library_error(error: &ascii_library::Error) -> CliError {
    use ascii_library::ErrorCode as C;
    let message = format!("{}: {}", error.code.as_str(), error.message);
    match error.code {
        C::EntryNotFound => CliError::dynamic(3, "library.not-installed", "validation", message),
        C::IdentityConflict => CliError::conflict("package.identity-conflict", message),
        C::IndexLocked => CliError::conflict("library.locked", message),
        C::IndexVersion | C::IndexCorrupt | C::IndexTooLarge => {
            CliError::dynamic(8, "library.index-unreadable", "io", message)
        }
        C::UnsafeDeletion => CliError::integrity("library.unsafe-deletion", message),
        C::Cancelled => CliError::cancelled("operation cancelled"),
        _ => CliError::dynamic(8, "library.storage", "io", message),
    }
}

/// Maps a shared-importer failure onto the CLI taxonomy. The importer's stable `import.*`
/// code is kept so the CLI and the desktop report the same identifier for the same archive.
pub(crate) fn import_error(error: &ImportError) -> CliError {
    let message = format!(
        "{} at {}: {}. {}",
        error.code.as_str(),
        error.location,
        error.message,
        error.action
    );
    let code = error.code.as_str();
    match error.code {
        ImportErrorCode::Cancelled => {
            CliError::cancelled("operation cancelled; nothing was installed")
        }
        ImportErrorCode::Io | ImportErrorCode::DiskFull => {
            CliError::dynamic(8, code, "io", message)
        }
        ImportErrorCode::IdentityConflict => {
            CliError::conflict("package.identity-conflict", message)
        }
        ImportErrorCode::Locked => CliError::conflict(code, message),
        ImportErrorCode::InstalledCorrupt
        | ImportErrorCode::SourceChanged
        | ImportErrorCode::Confinement
        | ImportErrorCode::UntrustedRoot => CliError::integrity(code, message),
        ImportErrorCode::Archive
        | ImportErrorCode::Manifest
        | ImportErrorCode::Scene
        | ImportErrorCode::Resources => CliError::dynamic(3, code, "validation", message),
    }
}

fn library_import_error(error: LibraryImportError) -> CliError {
    match error {
        LibraryImportError::Import(error) => import_error(&error),
        LibraryImportError::Conflict {
            stored_sha256,
            proposed_sha256,
            ..
        } => {
            let mut cli = CliError::conflict(
                "package.identity-conflict",
                "the same id and version is installed with different content; nothing was replaced",
            );
            cli.result = Some(json!({
                "installed_sha256": stored_sha256,
                "proposed_sha256": proposed_sha256,
                "installed": false,
                "applied": false,
            }));
            cli
        }
        LibraryImportError::IndexPending { receipt, error } => {
            let mut cli = CliError::dynamic(
                8,
                "library.index-pending",
                "io",
                format!(
                    "the package was committed but the library index could not be updated ({}); \
                     run the import again or `asciiwall reset` will not lose it",
                    error.code.as_str()
                ),
            );
            cli.result = Some(json!({
                "id": receipt.metadata.id,
                "version": receipt.metadata.version,
                "sha256": receipt.archive_sha256,
                "installed": true,
                "indexed": false,
                "applied": false,
            }));
            cli
        }
    }
}

/// Runs `work` with an importer cancel token that follows the CLI token, so Ctrl+C reaches
/// the shared importer between its bounded steps.
fn with_import_cancel<T>(token: &CancellationToken, work: impl FnOnce(&CancelToken) -> T) -> T {
    let cancel = CancelToken::new();
    if token.is_cancelled() {
        cancel.cancel();
    }
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::Acquire) {
                if token.is_cancelled() {
                    cancel.cancel();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
        let result = work(&cancel);
        done.store(true, std::sync::atomic::Ordering::Release);
        result
    })
}

/// Validates and installs an archive as an immutable, inactive library entry. A conflicting
/// identity (same id and version, different content) is returned as a conflict, never
/// replaced; other versions of the same id coexist. The package is never applied.
pub fn import(
    roots: &StorageRoots,
    archive: &Path,
    token: &CancellationToken,
) -> Result<Report, CliError> {
    let (package, _plan, mut file) = validate_archive(archive, token)?;
    let sha256 = file_sha256(&mut file, token)?;
    install_validated(roots, &package, &mut file, &sha256, token)
}

/// Installs an archive that already passed the CLI's static validation through the shared
/// importer and library index (`Library::import_archive`): private staging, actual-output
/// caps, resource validation, one atomic commit and the index identity guard.
pub(crate) fn install_validated(
    roots: &StorageRoots,
    package: &ValidatedPackage,
    file: &mut File,
    sha256: &str,
    token: &CancellationToken,
) -> Result<Report, CliError> {
    let manifest = &package.manifest;
    let mut library = open_library(roots)?;
    file.seek(SeekFrom::Start(0))
        .map_err(|error| io_error("cannot read package archive", &error))?;
    // Resources are decoded by the restricted worker process shipped beside the CLI when it
    // is present (PKG-007), otherwise by the bounded in-process decoders.
    let worker = ascii_package::default_resource_worker();
    let isolation = worker.isolation();
    let options = ImportOptions {
        worker,
        ..ImportOptions::default()
    };
    let imported = with_import_cancel(token, |cancel| {
        library.import_archive(file, cancel, &options, &InstallOptions::default())
    })
    .map_err(library_import_error)?;
    if imported.receipt.archive_sha256 != sha256 {
        // The file changed between validation and import; the importer hashed what it read.
        return Err(CliError::integrity(
            "package.integrity",
            "archive changed during import",
        ));
    }
    let already = imported.disposition == ImportDisposition::Deduplicated;
    let human = if already {
        format!(
            "already installed: {} {}\n",
            clip(&manifest.id),
            clip(&manifest.version)
        )
    } else {
        format!(
            "installed {} {} (not applied)\n",
            clip(&manifest.id),
            clip(&manifest.version)
        )
    };
    Ok(Report {
        command: "package.import",
        human,
        json: json!({
            "id": manifest.id, "version": manifest.version, "sha256": sha256,
            "installed": true, "already_installed": already, "applied": false,
            "location": imported.entry.location,
            "resource_isolation": isolation.label(),
        }),
    })
}

/// The managed tree of one installed version, after re-verifying it against its receipt.
pub(crate) fn installed_tree(
    library: &Library,
    id: &str,
    version: Option<&str>,
) -> Result<(ascii_library::LibraryEntry, PathBuf), CliError> {
    let mut matches: Vec<_> = library
        .entries()
        .into_iter()
        .filter(|entry| entry.id == id && version.is_none_or(|v| entry.version == v))
        .collect();
    let entry = match matches.len() {
        0 => {
            return Err(CliError::dynamic(
                3,
                "library.not-installed",
                "validation",
                "package is not installed",
            ));
        }
        1 => matches.remove(0),
        _ => {
            return Err(CliError::dynamic(
                2,
                "package.version-required",
                "usage",
                "several versions of this package are installed; choose one with --version",
            ));
        }
    };
    library
        .verify_entry(&entry.id, &entry.version)
        .map_err(|error| {
            CliError::integrity(
                "package.installed-corrupt",
                format!(
                    "the installed copy does not match its receipt ({}); remove and import it again",
                    error.code.as_str()
                ),
            )
        })?;
    let tree = entry
        .location
        .split('/')
        .fold(library.root().path().to_path_buf(), |path, part| {
            path.join(part)
        });
    Ok((entry, tree))
}

// ---------------------------------------------------------------------------------------------
// export
// ---------------------------------------------------------------------------------------------

const BLOCKED_LICENSES: [&str; 3] = ["NOASSERTION", "UNLICENSED", "NONE"];

fn looks_private(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    lower.starts_with("file:")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with('/')
        || lower.starts_with("\\\\")
        || lower.starts_with('~')
        || lower.contains(":\\")
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

fn collect_private(value: &Value, location: &str, hits: &mut Vec<String>) {
    match value {
        Value::String(text) if looks_private(text) => hits.push(location.to_owned()),
        Value::Array(list) => {
            for (index, item) in list.iter().enumerate() {
                collect_private(item, &format!("{location}[{index}]"), hits);
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                collect_private(item, &format!("{location}.{key}"), hits);
            }
        }
        _ => {}
    }
}

/// Rights and privacy review of an installed package prior to export.
#[derive(Debug)]
pub struct ExportReview {
    pub licenses: BTreeSet<String>,
    pub rights_blockers: Vec<String>,
    pub privacy_blockers: Vec<String>,
}

fn review_manifest(manifest: &Manifest) -> ExportReview {
    let mut licenses = BTreeSet::from([manifest.license.clone()]);
    let mut rights_blockers = Vec::new();
    for (index, asset) in manifest.assets.iter().enumerate() {
        licenses.insert(asset.license.clone());
        if BLOCKED_LICENSES.contains(&asset.license.as_str()) || asset.license.trim().is_empty() {
            rights_blockers.push(format!("$.assets[{index}].license"));
        }
    }
    if BLOCKED_LICENSES.contains(&manifest.license.as_str()) {
        rights_blockers.push("$.license".into());
    }
    let mut privacy_blockers = Vec::new();
    for (key, value) in &manifest.settings {
        if looks_private(key) {
            privacy_blockers.push(format!("$.settings.{}", clip(key)));
        }
        collect_private(
            value,
            &format!("$.settings.{}", clip(key)),
            &mut privacy_blockers,
        );
    }
    ExportReview {
        licenses,
        rights_blockers,
        privacy_blockers,
    }
}

/// Exports an installed package as a portable archive after rights and privacy review.
///
/// The review is always run; without `confirm_review` the export stops with a permission error
/// (exit 5) that summarizes the licenses, so nothing is written without explicit confirmation.
pub fn export(
    roots: &StorageRoots,
    id: &str,
    version: Option<&str>,
    output: &Path,
    confirm_review: bool,
    overwrite: bool,
    token: &CancellationToken,
) -> Result<Report, CliError> {
    let library = open_existing_library(roots)?.ok_or_else(|| {
        CliError::dynamic(
            3,
            "library.not-installed",
            "validation",
            "package is not installed",
        )
    })?;
    let (_entry, tree) = installed_tree(&library, id, version)?;
    let options = PackOptions {
        source: &tree,
        output,
        overwrite,
        verify_declared: true,
    };
    // Verifies the installed tree against its manifest and validates it again.
    let packed = prepare_pack(&options, token)?;
    let review = review_manifest(&packed.validated.manifest);
    let licenses: Vec<&String> = review.licenses.iter().collect();
    if !review.rights_blockers.is_empty() {
        return Err(CliError::dynamic(
            3,
            "package.rights-review-failed",
            "validation",
            format!(
                "rights review failed at {}",
                review.rights_blockers.join(", ")
            ),
        ));
    }
    if !review.privacy_blockers.is_empty() {
        return Err(CliError::dynamic(
            3,
            "package.privacy-review-failed",
            "validation",
            format!(
                "privacy review failed: settings contain local paths or network locations at {}",
                review.privacy_blockers.join(", ")
            ),
        ));
    }
    if !confirm_review {
        return Err(CliError::dynamic(
            5,
            "package.review-required",
            "permission",
            format!(
                "rights/privacy review passed (licenses: {}); re-run with --confirm-review to export",
                licenses
                    .iter()
                    .map(|l| clip(l))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    let mut report = pack(&options, token)?;
    report.command = "package.export";
    report.json["review"] = json!({
        "confirmed": true,
        "licenses": licenses,
        "rights": "passed",
        "privacy": "passed",
    });
    report.human = format!("exported {} (review confirmed)\n", clip(id));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::looks_private;

    #[test]
    fn privacy_review_flags_local_paths_and_network_locations() {
        for text in [
            "C:\\Users\\me\\x.png",
            "c:/media/x.png",
            "\\\\server\\share",
            "/home/me/x",
            "~/x",
            "file:///x",
            "https://example.com/x",
        ] {
            assert!(looks_private(text), "{text}");
        }
        for text in ["monochrome", "ripple", "package-font", "assets/clip.webm"] {
            assert!(!looks_private(text), "{text}");
        }
    }
}
