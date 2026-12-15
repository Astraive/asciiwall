//! `bake --format package`: a portable `.asciiwall` whose source is the baked ASCII clip
//! (VID-014 delegating package output to PKG-009/PKG-010).
//!
//! The clip is not renamed into a package. It is first committed through its own export
//! transaction (`ClipExportProducer`, validated by the clip reader) into a private directory
//! beside the destination. A manifest is then built from a user-supplied descriptor (identity,
//! authors, license and license files), checked by the shared manifest validator, and the
//! package is planned, packed and import-validated by the package crates inside the
//! destination's export transaction (`PackageExportProducer`). The private directory is
//! removed whether or not the package is committed.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ascii_core::CancellationToken;
use ascii_package::{
    Asset, AssetInventory, Author, Capabilities, DirContents, EngineRequirement, ImportOptions,
    InventoryEntry, MANIFEST_PATH, MAX_MANIFEST_BYTES, Manifest, PackContents, PackageDigest,
    PackageSource, Source, validate_portable_path,
};
use ascii_render::commit::ExportReceipt;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::diagnostic::CliError;

/// Package path of the baked clip.
pub(crate) const CLIP_PATH: &str = "media/bake.ascii-clip";
const CLIP_MEDIA_TYPE: &str = "application/vnd.asciiwall.ascii-clip";
/// License texts are small documents; anything larger is refused before packing.
const MAX_LICENSE_FILE_BYTES: u64 = 1024 * 1024;

/// Package identity and rights supplied by the creator. Paths in `license_files` are portable
/// package paths, read relative to the descriptor's directory. Unknown keys are refused.
#[derive(Debug)]
pub(crate) struct PackageDescriptor {
    id: String,
    version: String,
    name: String,
    summary: String,
    authors: Vec<Author>,
    license: String,
    license_files: Vec<String>,
    tags: Vec<String>,
    settings: BTreeMap<String, Value>,
}

const DESCRIPTOR_KEYS: [&str; 9] = [
    "id",
    "version",
    "name",
    "summary",
    "authors",
    "license",
    "license_files",
    "tags",
    "settings",
];

fn field(object: &Map<String, Value>, key: &str, required: bool) -> Result<Value, CliError> {
    match object.get(key) {
        Some(value) => Ok(value.clone()),
        None if required => Err(descriptor_error(format!(
            "the package descriptor needs \"{key}\""
        ))),
        None => Ok(Value::Null),
    }
}

fn typed_error(key: &str) -> CliError {
    descriptor_error(format!(
        "the package descriptor's \"{key}\" has the wrong type"
    ))
}

fn text(object: &Map<String, Value>, key: &str) -> Result<String, CliError> {
    serde_json::from_value::<String>(field(object, key, true)?).map_err(|_| typed_error(key))
}

fn texts(object: &Map<String, Value>, key: &str, required: bool) -> Result<Vec<String>, CliError> {
    match field(object, key, required)? {
        Value::Null => Ok(Vec::new()),
        value => serde_json::from_value::<Vec<String>>(value).map_err(|_| typed_error(key)),
    }
}

impl PackageDescriptor {
    fn parse(bytes: &[u8]) -> Result<Self, CliError> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|_| descriptor_error("the package descriptor is not valid JSON"))?;
        let object = value
            .as_object()
            .ok_or_else(|| descriptor_error("the package descriptor must be a JSON object"))?;
        if let Some(unknown) = object
            .keys()
            .find(|key| !DESCRIPTOR_KEYS.contains(&key.as_str()))
        {
            return Err(descriptor_error(format!(
                "the package descriptor has an unknown key \"{}\"",
                sanitize(unknown)
            )));
        }
        let settings = match field(object, "settings", false)? {
            Value::Null => BTreeMap::new(),
            value => serde_json::from_value::<BTreeMap<String, Value>>(value)
                .map_err(|_| typed_error("settings"))?,
        };
        Ok(Self {
            id: text(object, "id")?,
            version: text(object, "version")?,
            name: text(object, "name")?,
            summary: text(object, "summary")?,
            authors: serde_json::from_value::<Vec<Author>>(field(object, "authors", true)?)
                .map_err(|_| typed_error("authors"))?,
            license: text(object, "license")?,
            license_files: texts(object, "license_files", true)?,
            tags: texts(object, "tags", false)?,
            settings,
        })
    }
}

/// A descriptor with its license files read and hashed.
pub(crate) struct ResolvedDescriptor {
    descriptor: PackageDescriptor,
    directory: PathBuf,
    licenses: BTreeMap<String, (u64, String)>,
}

fn descriptor_error(message: impl Into<std::borrow::Cow<'static, str>>) -> CliError {
    CliError::dynamic(3, "package.descriptor", "validation", message)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sanitize(text: &str) -> String {
    text.chars()
        .take(80)
        .map(|c| if c.is_ascii_graphic() { c } else { '?' })
        .collect()
}

/// Reads and checks the descriptor and every license file it lists, before any frame is baked.
pub(crate) fn resolve_descriptor(
    path: &Path,
    cancellation: &CancellationToken,
) -> Result<ResolvedDescriptor, CliError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| CliError::io("cannot read the package descriptor"))?;
    if !metadata.is_file() {
        return Err(descriptor_error(
            "the package descriptor must be a regular file",
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_MANIFEST_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| CliError::io("cannot read the package descriptor"))?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(CliError::resource(
            "package descriptor exceeds the manifest size limit",
        ));
    }
    let descriptor = PackageDescriptor::parse(&bytes)?;
    if descriptor.license_files.is_empty() {
        return Err(descriptor_error(
            "the package descriptor must list at least one license file",
        ));
    }
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let contents = DirContents::new(&directory);
    let mut licenses = BTreeMap::new();
    for license in &descriptor.license_files {
        if cancellation.is_cancelled() {
            return Err(CliError::cancelled("bake was cancelled"));
        }
        if validate_portable_path(license.as_bytes()).is_err()
            || license.eq_ignore_ascii_case(CLIP_PATH)
            || license.eq_ignore_ascii_case(MANIFEST_PATH)
        {
            return Err(descriptor_error(format!(
                "license file {} is not a usable portable package path",
                sanitize(license)
            )));
        }
        let data = contents.read(license).map_err(|_| {
            descriptor_error(format!(
                "license file {} cannot be read as a regular file next to the descriptor",
                sanitize(license)
            ))
        })?;
        if data.len() as u64 > MAX_LICENSE_FILE_BYTES {
            return Err(CliError::resource("a license file exceeds 1 MiB"));
        }
        if licenses
            .insert(
                license.clone(),
                (data.len() as u64, hex(&Sha256::digest(&data))),
            )
            .is_some()
        {
            return Err(descriptor_error(format!(
                "license file {} is listed twice",
                sanitize(license)
            )));
        }
    }
    Ok(ResolvedDescriptor {
        descriptor,
        directory,
        licenses,
    })
}

/// Supplies the staged clip and the descriptor's license files, each only if its bytes still
/// match what was validated.
struct BakedContents<'a> {
    clip: &'a Path,
    clip_expected: (u64, String),
    licenses: DirContents,
    expected: &'a BTreeMap<String, (u64, String)>,
}

impl PackContents for BakedContents<'_> {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        let (bytes, expected) = if path == CLIP_PATH {
            (fs::read(self.clip)?, &self.clip_expected)
        } else {
            let expected = self
                .expected
                .get(path)
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            (self.licenses.read(path)?, expected)
        };
        if bytes.len() as u64 != expected.0 || hex(&Sha256::digest(&bytes)) != expected.1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file changed after validation",
            ));
        }
        Ok(bytes)
    }
}

/// Private directory beside the destination, removed on drop.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn staging_beside(output: &Path) -> Result<Staging, CliError> {
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    for _ in 0..16 {
        let path = parent.join(format!(
            ".asciiwall-bake-{}",
            crate::package::unique_suffix()
        ));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(Staging(path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return Err(CliError::permission("cannot create bake staging"));
            }
            Err(_) => return Err(CliError::io("cannot create bake staging")),
        }
    }
    Err(CliError::io("cannot create bake staging"))
}

/// The committed package and the clip it carries.
pub(crate) struct BakedPackage {
    pub receipt: ExportReceipt,
    pub clip: ExportReceipt,
    pub digest: PackageDigest,
    pub isolation: &'static str,
}

fn manifest_for(resolved: &ResolvedDescriptor, clip: &ExportReceipt) -> Manifest {
    let descriptor = &resolved.descriptor;
    let mut assets = vec![Asset {
        path: CLIP_PATH.to_owned(),
        media_type: CLIP_MEDIA_TYPE.to_owned(),
        sha256: hex(&clip.output_digest),
        size: clip.output_bytes,
        license: descriptor.license.clone(),
        attribution: None,
    }];
    for (path, (size, sha256)) in &resolved.licenses {
        assets.push(Asset {
            path: path.clone(),
            media_type: "text/plain".to_owned(),
            sha256: sha256.clone(),
            size: *size,
            license: descriptor.license.clone(),
            attribution: None,
        });
    }
    Manifest {
        format: "asciiwall".to_owned(),
        format_version: "1.0".to_owned(),
        id: descriptor.id.clone(),
        version: descriptor.version.clone(),
        name: descriptor.name.clone(),
        summary: descriptor.summary.clone(),
        authors: descriptor.authors.clone(),
        license: descriptor.license.clone(),
        license_files: descriptor.license_files.clone(),
        engine: EngineRequirement {
            min_version: env!("CARGO_PKG_VERSION").to_owned(),
            features_required: Vec::new(),
        },
        source: Source::AsciiClip {
            path: CLIP_PATH.to_owned(),
        },
        assets,
        settings: descriptor.settings.clone(),
        capabilities: Capabilities {
            required: Vec::new(),
            optional: Vec::new(),
        },
        tags: descriptor.tags.clone(),
        preview: None,
        fallback: None,
        font: None,
        provenance: None,
    }
}

/// Bakes the clip with `bake_clip` into private staging, then commits the package to `output`.
pub(crate) fn publish(
    resolved: &ResolvedDescriptor,
    output: &Path,
    overwrite: bool,
    cancellation: &CancellationToken,
    bake_clip: impl FnOnce(&Path) -> Result<ExportReceipt, CliError>,
) -> Result<BakedPackage, CliError> {
    let staging = staging_beside(output)?;
    let clip_path = staging.0.join("bake.ascii-clip");
    let clip = bake_clip(&clip_path)?;

    let manifest = manifest_for(resolved, &clip);
    // The shared manifest validator checks identity, license and settings before packing.
    let manifest_bytes = serde_json::to_vec(&manifest).map_err(|_| {
        CliError::dynamic(
            15,
            "cli.internal",
            "internal",
            "manifest serialization failed",
        )
    })?;
    let inventory = AssetInventory {
        assets: manifest
            .assets
            .iter()
            .map(|asset| {
                (
                    asset.path.clone(),
                    InventoryEntry {
                        size: asset.size,
                        sha256: asset.sha256.clone(),
                    },
                )
            })
            .collect(),
        ..AssetInventory::default()
    };
    crate::package::validate_parts(&manifest_bytes, inventory, None)?;

    let source = PackageSource::from_installed_manifest(&manifest);
    let contents = BakedContents {
        clip: &clip_path,
        clip_expected: (clip.output_bytes, hex(&clip.output_digest)),
        licenses: DirContents::new(&resolved.directory),
        expected: &resolved.licenses,
    };
    let worker = ascii_package::default_resource_worker();
    let isolation = worker.isolation().label();
    let producer = ascii_render::PackageExportProducer::new(
        &source,
        &contents,
        ascii_package::PackOptions::default(),
        output,
    )
    .with_import_options(ImportOptions {
        worker,
        ..ImportOptions::default()
    });
    #[cfg(windows)]
    let committer = crate::export::CliCommitter::new(None);
    #[cfg(not(windows))]
    let committer = crate::export::CliCommitter::new();
    let receipt = crate::export::run_export(&producer, &committer, output, overwrite, cancellation)
        .map_err(crate::export::failure_error)?;
    let digest = producer.package_digest().ok_or_else(|| {
        CliError::dynamic(
            15,
            "cli.internal",
            "internal",
            "package committed without a validated package receipt",
        )
    })?;
    drop(staging);
    Ok(BakedPackage {
        receipt,
        clip,
        digest,
        isolation,
    })
}
