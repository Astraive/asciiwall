//! SDK-010: packing and reproducing TypeScript + CSS scene projects.
//!
//! - `asciiwall package pack <project> --output <file>` compiles the project exactly like
//!   `asciiwall build` (in memory, writing nothing into the project), then stages the project's
//!   package directory (`package/` by default: `manifest.source.json`, previews, the fallback
//!   image and licence files) together with the compiled `scene.json` and packs that tree with
//!   the shared packer. The sources, stylesheet and source map are never staged: a package
//!   directory that contains `src/`, `*.ts`, `*.css`, `*.map.json` or a renamed source map is
//!   refused by name or by content, and the packer refuses them again. The manifest's source
//!   is the compiled scene, and the engine features (`scene-program-v1`) and capabilities the
//!   compiler reports are merged into it. The archive then goes through the same library
//!   import validation as every other pack (schema 1.4, the program verifier, the budget
//!   preflight and the restricted resource worker) before it is published.
//! - `asciiwall build <project> --check --reproduce <package>` rebuilds the project and
//!   compares the result with the `scene.json` packed in `<package>` byte for byte, for
//!   curated library intake. A mismatch names the first differing JSON pointer (and the first
//!   one outside the provenance-only `authoring` block) and the compiler version recorded in
//!   the packed scene's `authoring` block.
//!
//! Nothing here executes source text, opens a socket or starts a process (SEC-006, SEC-007).

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ascii_core::CancellationToken;
use serde_json::{Map, Value, json};

use crate::author::{self, Compiled, Project, display, sha256_hex};
use crate::diagnostic::CliError;
use crate::package::{self, PackOptions, Report, SOURCE_DESCRIPTOR};

/// The packed scene's path when the descriptor names none.
const DEFAULT_SCENE_PATH: &str = "scene.json";
/// The manifest name of the compiler's `pointer` capability.
const POINTER_CAPABILITY: &str = "pointer-position";

fn invalid(code: &'static str, message: impl Into<String>) -> CliError {
    CliError::dynamic(3, code, "validation", message.into())
}

/// Compiles `project` and returns the build, or the build failure (exit 3, nothing written).
fn compile_project(project: &Project, token: &CancellationToken) -> Result<Compiled, CliError> {
    let sources = author::read_sources(project)?;
    let compiled = author::compile(project, sources, &|| token.is_cancelled())
        .ok_or_else(|| CliError::cancelled("the build was cancelled; nothing was written"))?;
    if token.is_cancelled() {
        return Err(CliError::cancelled(
            "the build was cancelled; nothing was written",
        ));
    }
    if compiled.output.build.is_none() || compiled.output.has_errors() {
        return Err(author::build_failed(&compiled, project));
    }
    Ok(compiled)
}

/// A private staging directory under the system temporary directory, removed on drop.
struct Staging(PathBuf);

impl Staging {
    fn create() -> Result<Self, CliError> {
        let path =
            std::env::temp_dir().join(format!("asciiwall-pack-{}", package::unique_suffix()));
        fs::create_dir(&path)
            .map_err(|error| author::io_error("cannot create a packing staging folder", &error))?;
        Ok(Self(path))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Appends `value` to the string array at `object[key]`, creating it, unless already present.
fn merge_string(object: &mut Map<String, Value>, key: &str, value: &str) -> Result<(), CliError> {
    let entry = object
        .entry(key.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    let Value::Array(items) = entry else {
        return Err(invalid(
            "package.descriptor",
            format!("{SOURCE_DESCRIPTOR}: `{key}` must be an array"),
        ));
    };
    if !items.iter().any(|item| item.as_str() == Some(value)) {
        items.push(json!(value));
    }
    Ok(())
}

/// The descriptor of the package: the author's `manifest.source.json` with the compiled scene
/// as its source and the compiler's features and capabilities merged in. Returns the
/// descriptor and the packed scene path.
fn complete_descriptor(
    bytes: &[u8],
    features: &[&str],
    capabilities: &[&str],
) -> Result<(Value, String), CliError> {
    let mut descriptor: Value = serde_json::from_slice(bytes).map_err(|_| {
        invalid(
            "package.descriptor",
            format!("{SOURCE_DESCRIPTOR} is not valid JSON"),
        )
    })?;
    let object = descriptor.as_object_mut().ok_or_else(|| {
        invalid(
            "package.descriptor",
            format!("{SOURCE_DESCRIPTOR} must be a JSON object"),
        )
    })?;
    let scene_path = match object.get("source") {
        None => DEFAULT_SCENE_PATH.to_owned(),
        Some(source) => {
            let kind = source.get("kind").and_then(Value::as_str);
            let path = source.get("path").and_then(Value::as_str);
            match (kind, path) {
                (Some("scene"), Some(path)) => path.to_owned(),
                (Some("scene"), None) => DEFAULT_SCENE_PATH.to_owned(),
                _ => {
                    return Err(invalid(
                        "package.descriptor",
                        format!(
                            "{SOURCE_DESCRIPTOR}: a scene project packs a scene; `source.kind` must be `scene` (or omit `source`)"
                        ),
                    ));
                }
            }
        }
    };
    if !scene_path.ends_with(".json")
        || ascii_package::authoring_input_reason(&scene_path).is_some()
    {
        return Err(invalid(
            "package.descriptor",
            format!("{SOURCE_DESCRIPTOR}: `source.path` must name a .json scene document"),
        ));
    }
    object.insert(
        "source".to_owned(),
        json!({ "kind": "scene", "path": scene_path }),
    );
    let engine = object
        .entry("engine".to_owned())
        .or_insert_with(|| json!({ "min_version": env!("CARGO_PKG_VERSION") }));
    let Value::Object(engine) = engine else {
        return Err(invalid(
            "package.descriptor",
            format!("{SOURCE_DESCRIPTOR}: `engine` must be an object"),
        ));
    };
    for feature in features {
        merge_string(engine, "features_required", feature)?;
    }
    if !capabilities.is_empty() {
        let declared = object
            .entry("capabilities".to_owned())
            .or_insert_with(|| json!({ "required": [], "optional": [] }));
        let Value::Object(declared) = declared else {
            return Err(invalid(
                "package.descriptor",
                format!("{SOURCE_DESCRIPTOR}: `capabilities` must be an object"),
            ));
        };
        for capability in capabilities {
            let name = if *capability == "pointer" {
                POINTER_CAPABILITY
            } else {
                capability
            };
            let required = declared
                .get("required")
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(name)));
            // Pointer input is consent-gated, so a capability the author did not require is
            // declared optional.
            if !required {
                merge_string(declared, "optional", name)?;
            }
        }
    }
    Ok((descriptor, scene_path))
}

/// `asciiwall package pack <project>`: build, then pack the compiled scene with the project's
/// package directory.
pub(crate) fn pack_project(
    options: &PackOptions<'_>,
    token: &CancellationToken,
) -> Result<Report, CliError> {
    let project = author::load_project(options.source)?;
    package::check_output_target(options.output, options.overwrite)?;
    let package_dir = project.path(&project.package);
    if !fs::symlink_metadata(&package_dir).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(invalid(
            "package.project-package-missing",
            format!(
                "{} has no `{}/` directory; add {}/{SOURCE_DESCRIPTOR} (id, version, name, summary, authors, license) with the previews, fallback image and licence files to pack",
                display(options.source),
                project.package,
                project.package
            ),
        ));
    }
    let compiled = compile_project(&project, token)?;
    let build = compiled
        .output
        .build
        .as_ref()
        .ok_or_else(|| author::build_failed(&compiled, &project))?;

    let mut files = std::collections::BTreeMap::new();
    package::walk_source(None, &package_dir, "", 1, &mut files)?;
    let descriptor_path = files
        .remove(SOURCE_DESCRIPTOR)
        .ok_or_else(|| {
            invalid(
                "package.descriptor",
                format!(
                    "{}/{SOURCE_DESCRIPTOR} is missing; it holds the package id, version, name, licence and previews",
                    project.package
                ),
            )
        })?;
    if files.contains_key(ascii_package::MANIFEST_PATH) {
        return Err(invalid(
            "package.descriptor",
            format!(
                "{}/manifest.json would be replaced by the packed manifest; keep only {SOURCE_DESCRIPTOR}",
                project.package
            ),
        ));
    }
    let descriptor_bytes = author::read_bounded(&descriptor_path, 1 << 20)
        .map_err(|error| author::io_error("cannot read the package descriptor", &error))?
        .ok_or_else(|| CliError::resource("the package descriptor exceeds 1 MiB"))?;
    let (descriptor, scene_path) =
        complete_descriptor(&descriptor_bytes, &build.features, &build.capabilities)?;
    if files.contains_key(&scene_path) {
        return Err(invalid(
            "package.project-scene-conflict",
            format!(
                "{}/{scene_path} would be replaced by the compiled scene; remove it (the build writes it)",
                project.package
            ),
        ));
    }

    let staging = Staging::create()?;
    for (relative, source) in &files {
        if token.is_cancelled() {
            return Err(CliError::cancelled(
                "operation cancelled; nothing was written",
            ));
        }
        let mut target = staging.0.clone();
        for part in relative.split('/') {
            target.push(part);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| author::io_error("cannot stage the package files", &error))?;
        }
        fs::copy(source, &target)
            .map_err(|error| author::io_error("cannot stage the package files", &error))?;
    }
    let write = |relative: &str, bytes: &[u8]| -> Result<(), CliError> {
        let mut target = staging.0.clone();
        for part in relative.split('/') {
            target.push(part);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| author::io_error("cannot stage the package files", &error))?;
        }
        let mut file = fs::File::create(&target)
            .map_err(|error| author::io_error("cannot stage the package files", &error))?;
        file.write_all(bytes)
            .map_err(|error| author::io_error("cannot stage the package files", &error))
    };
    write(&scene_path, build.scene_json.as_bytes())?;
    let mut descriptor_text = serde_json::to_string_pretty(&descriptor).map_err(|_| {
        CliError::dynamic(
            15,
            "cli.internal",
            "internal",
            "descriptor serialization failed",
        )
    })?;
    descriptor_text.push('\n');
    write(SOURCE_DESCRIPTOR, descriptor_text.as_bytes())?;

    let staged = PackOptions {
        source: &staging.0,
        ..*options
    };
    let packed = package::prepare_pack(&staged, token)?;
    let published = package::publish_package(
        &packed,
        &staging.0,
        options.output,
        options.overwrite,
        token,
    )?;
    let manifest = &packed.validated.manifest;
    let scene_sha256 = sha256_hex(build.scene_json.as_bytes());
    let mut result = package::published_json(manifest, &published);
    result["build"] = json!({
        "project": project.id,
        "compiler": ascii_author::codegen::COMPILER,
        "compiler_version": ascii_author::codegen::COMPILER_VERSION,
        "scene": scene_path,
        "scene_sha256": scene_sha256,
        "features": build.features,
        "capabilities": build.capabilities,
        "programs": build.report.programs.len(),
        "warnings": compiled.warnings(),
    });
    let mut human = compiled.render_human(false);
    human.push_str(&format!(
        "built `{}` and packed {} {} ({} assets; {scene_path} sha256 {scene_sha256}); sources, stylesheet and source map are not packaged\n",
        project.id,
        package::clip(&manifest.id),
        package::clip(&manifest.version),
        manifest.assets.len(),
    ));
    Ok(Report {
        command: "package.pack",
        human,
        json: result,
    })
}

// ---------------------------------------------------------------------------------------------
// build --check --reproduce
// ---------------------------------------------------------------------------------------------

fn escape_pointer(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// The RFC 6901 pointer of the first difference between `a` and `b` in document order (object
/// keys by byte order, as the canonical writer sorts them), skipping the top-level members in
/// `skip`. `None` when they are equal.
pub(crate) fn first_difference(a: &Value, b: &Value, skip: &[&str]) -> Option<String> {
    fn walk(a: &Value, b: &Value, path: &mut String, skip: &[&str]) -> Option<String> {
        match (a, b) {
            (Value::Object(a), Value::Object(b)) => {
                let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
                for key in keys {
                    if path.is_empty() && skip.contains(&key.as_str()) {
                        continue;
                    }
                    let length = path.len();
                    path.push('/');
                    path.push_str(&escape_pointer(key));
                    let found = match (a.get(key), b.get(key)) {
                        (Some(a), Some(b)) => walk(a, b, path, &[]),
                        _ => Some(path.clone()),
                    };
                    if found.is_some() {
                        return found;
                    }
                    path.truncate(length);
                }
                None
            }
            (Value::Array(a), Value::Array(b)) => {
                for index in 0..a.len().max(b.len()) {
                    let length = path.len();
                    path.push_str(&format!("/{index}"));
                    let found = match (a.get(index), b.get(index)) {
                        (Some(a), Some(b)) => walk(a, b, path, &[]),
                        _ => Some(path.clone()),
                    };
                    if found.is_some() {
                        return found;
                    }
                    path.truncate(length);
                }
                None
            }
            (a, b) if a == b => None,
            _ => Some(path.clone()),
        }
    }
    walk(a, b, &mut String::new(), skip)
}

fn authoring_field(scene: &Value, key: &str) -> Value {
    scene
        .get("authoring")
        .and_then(|authoring| authoring.get(key))
        .cloned()
        .unwrap_or(Value::Null)
}

/// `asciiwall build <project> --check --reproduce <package>`.
pub(crate) fn reproduce(
    project: &Project,
    compiled: &Compiled,
    archive: &Path,
    token: &CancellationToken,
) -> Result<Report, CliError> {
    let build = compiled
        .output
        .build
        .as_ref()
        .ok_or_else(|| author::build_failed(compiled, project))?;
    let (validated, packed) = package::validated_scene_bytes(archive, token)?;
    let rebuilt = build.scene_json.as_bytes();
    let packed_json: Value = serde_json::from_slice(&packed).unwrap_or(Value::Null);
    let rebuilt_json: Value = serde_json::from_slice(rebuilt).unwrap_or(Value::Null);
    let shown = display(archive);
    let mut result = json!({
        "project": project.id,
        "package": {
            "path": shown,
            "id": validated.manifest.id,
            "version": validated.manifest.version,
        },
        "packed": {
            "sha256": sha256_hex(&packed),
            "bytes": packed.len(),
            "compiler": authoring_field(&packed_json, "compiler"),
            "compiler_version": authoring_field(&packed_json, "compiler_version"),
            "input_sha256": authoring_field(&packed_json, "input_sha256"),
        },
        "rebuilt": {
            "sha256": sha256_hex(rebuilt),
            "bytes": rebuilt.len(),
            "compiler": ascii_author::codegen::COMPILER,
            "compiler_version": ascii_author::codegen::COMPILER_VERSION,
            "input_sha256": authoring_field(&rebuilt_json, "input_sha256"),
        },
        "match": packed == rebuilt,
    });
    if packed == rebuilt {
        return Ok(Report {
            command: "build",
            human: format!(
                "reproduced: the scene.json packed in {shown} matches a clean build of `{}` byte for byte (sha256 {}, {} {})\n",
                project.id,
                sha256_hex(rebuilt),
                ascii_author::codegen::COMPILER,
                ascii_author::codegen::COMPILER_VERSION,
            ),
            json: result,
        });
    }
    let first = first_difference(&packed_json, &rebuilt_json, &[]).unwrap_or_default();
    let first_scene = first_difference(&packed_json, &rebuilt_json, &["authoring"]);
    result["first_difference"] = json!(first);
    result["first_scene_difference"] = json!(first_scene);
    let packed_version = authoring_field(&packed_json, "compiler_version");
    let version_note = match packed_version.as_str() {
        Some(version) if version == ascii_author::codegen::COMPILER_VERSION => format!(
            "both built by {} {version}",
            ascii_author::codegen::COMPILER
        ),
        Some(version) => format!(
            "packed by {} {version}, rebuilt by {}",
            ascii_author::codegen::COMPILER,
            ascii_author::codegen::COMPILER_VERSION
        ),
        None => "the packed scene records no compiler version".to_owned(),
    };
    let pointer = if first.is_empty() {
        "the documents are equal JSON but differ in bytes (not canonical output)".to_owned()
    } else {
        format!("first differing JSON pointer {first}")
    };
    let scene_note = match &first_scene {
        Some(pointer) if *pointer != first => {
            format!("; first difference outside `authoring`: {pointer}")
        }
        None if !first.is_empty() => "; only the provenance `authoring` block differs".to_owned(),
        _ => String::new(),
    };
    let mut error = CliError::dynamic(
        3,
        "build.reproduce-mismatch",
        "validation",
        format!(
            "not reproducible: the scene.json packed in {shown} differs from a clean build of `{}`: {pointer}{scene_note} ({version_note})",
            project.id
        ),
    );
    error.result = Some(result);
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_difference_follows_document_order_and_escapes() {
        let a = json!({"a": 1, "b": {"x/y": [1, 2, 3]}, "c": 3});
        assert_eq!(first_difference(&a, &a, &[]), None);
        let b = json!({"a": 1, "b": {"x/y": [1, 2, 4]}, "c": 4});
        assert_eq!(first_difference(&a, &b, &[]).as_deref(), Some("/b/x~1y/2"));
        let c = json!({"a": 1, "b": {"x/y": [1, 2]}, "c": 3});
        assert_eq!(first_difference(&a, &c, &[]).as_deref(), Some("/b/x~1y/2"));
        let d = json!({"a": 2, "b": {"x/y": [1, 2, 3]}, "c": 4});
        assert_eq!(first_difference(&a, &d, &["a"]).as_deref(), Some("/c"));
        let e = json!({"a": 1, "b": {"x/y": [1, 2, 3]}});
        assert_eq!(first_difference(&a, &e, &[]).as_deref(), Some("/c"));
        assert_eq!(
            first_difference(&json!(1), &json!(2), &[]).as_deref(),
            Some("")
        );
    }

    #[test]
    fn descriptors_gain_the_compiled_source_features_and_pointer() {
        let features = ["scene-program-v1"];
        let pointer = ["pointer"];
        let (descriptor, path) = complete_descriptor(
            br#"{"id": "x", "engine": {"min_version": "0.1.0", "features_required": ["scene-v1"]}}"#,
            &features,
            &pointer,
        )
        .unwrap();
        assert_eq!(path, "scene.json");
        assert_eq!(
            descriptor["source"],
            json!({"kind": "scene", "path": "scene.json"})
        );
        assert_eq!(
            descriptor["engine"]["features_required"],
            json!(["scene-v1", "scene-program-v1"])
        );
        assert_eq!(
            descriptor["capabilities"]["optional"],
            json!(["pointer-position"])
        );
        // A required pointer stays required and is not repeated as optional.
        let (descriptor, _) = complete_descriptor(
            br#"{"capabilities": {"required": ["pointer-position"], "optional": []}}"#,
            &features,
            &pointer,
        )
        .unwrap();
        assert_eq!(descriptor["capabilities"]["optional"], json!([]));
        for bad in [
            &br#"{"source": {"kind": "image", "path": "a.png"}}"#[..],
            br#"{"source": {"kind": "scene", "path": "scene.map.json"}}"#,
            br#"{"source": {"kind": "scene", "path": "scene.ts"}}"#,
            br#"[]"#,
        ] {
            assert!(complete_descriptor(bad, &features, &pointer).is_err());
        }
    }
}
