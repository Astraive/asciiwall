// Installed library scene packages the desktop host can apply live (INT-007).
//
// The desktop's compatibility profile is the engine profile (`ascii_scene::engine_host_profile`):
// it advertises `scene-v1` and the scene extension features that have a generator, and no
// codecs, package fonts or capability feeds, because the live desktop path plays procedural
// scenes only. A package from the managed library becomes selectable only when every check
// passes:
//
// 1. its committed tree re-verifies byte for byte against its import receipt;
// 2. its manifest names a scene source, and the scene passes the shared validator again;
// 3. the compatibility query against this host reports `stored: valid, activation: live`;
// 4. the scene's output node activates into a first-party generator.
//
// Anything else is listed as skipped with a short, display-safe reason and is never activated.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use ascii_package::{
    Activation, HostProfile, LibraryRoot, MANIFEST_PATH, MAX_MANIFEST_BYTES, MAX_SCENE_BYTES,
    Manifest, PackageFacts, SemVer, Source, StoredValidity, Trust, display_safe,
    evaluate_compatibility, validate_scene, verify_installed,
};
use ascii_scene::{ActivatedNode, HostSupport, activate_from_scene, engine_host_profile};

/// Built-in scene packages use this prefix; library packages may not shadow them.
pub(crate) const BUILTIN_PREFIX: &str = "scene.";
/// Upper bound of installed trees inspected in one scan.
pub(crate) const MAX_SCANNED_PACKAGES: usize = 64;
/// Upper bound of a display name shown in the controls.
const MAX_NAME_CHARS: usize = 48;

/// The desktop host's compatibility profile for this build.
pub(crate) fn desktop_host_profile() -> HostProfile {
    let version = SemVer::parse(env!("CARGO_PKG_VERSION"))
        .unwrap_or_else(|_| unreachable!("the crate version is valid SemVer"));
    engine_host_profile(version, HostSupport::default())
}

/// One applicable library scene.
#[derive(Clone, Debug)]
pub(crate) struct LibraryScene {
    pub(crate) package_id: String,
    pub(crate) version: String,
    /// Display-safe, bounded name.
    pub(crate) name: String,
    pub(crate) archive_sha256: String,
    pub(crate) node: ActivatedNode,
}

/// Why an installed tree is not offered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SkipReason {
    /// The tree no longer matches its receipt, or cannot be read.
    Corrupt,
    NotAScene,
    InvalidScene,
    /// The compatibility query refused live activation; reason codes are bounded and ASCII.
    Incompatible(Vec<&'static str>),
    /// The output node has no generator activation path in the live desktop.
    NotActivatable(String),
    /// The id is reserved for built-in scenes or is not a plain package identifier.
    ReservedId,
    /// A newer version of the same package is offered instead.
    OlderVersion,
}

impl SkipReason {
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Corrupt => "its installed files changed or cannot be read".to_owned(),
            Self::NotAScene => "it is not a procedural scene".to_owned(),
            Self::InvalidScene => "its scene failed validation".to_owned(),
            Self::Incompatible(codes) => format!("not compatible ({})", codes.join(", ")),
            Self::NotActivatable(kind) => {
                format!(
                    "its {} output cannot run on the live desktop yet",
                    display_safe(kind)
                )
            }
            Self::ReservedId => "its identifier is reserved".to_owned(),
            Self::OlderVersion => "a newer version is installed".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LibraryScan {
    /// Applicable scenes ordered by package id.
    pub(crate) scenes: Vec<LibraryScene>,
    /// `(label, reason)` for each installed tree that is not offered.
    pub(crate) skipped: Vec<(String, SkipReason)>,
}

impl LibraryScan {
    pub(crate) fn find(&self, package_id: &str) -> Option<&LibraryScene> {
        self.scenes
            .iter()
            .find(|scene| scene.package_id == package_id)
    }
}

fn is_digest(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn bounded_name(name: &str) -> String {
    let safe = display_safe(name);
    let mut out: String = safe.chars().take(MAX_NAME_CHARS).collect();
    if safe.chars().count() > MAX_NAME_CHARS {
        out.push_str("...");
    }
    out
}

fn inspect(
    root: &LibraryRoot,
    packages: &Path,
    digest: &str,
    profile: &HostProfile,
) -> Result<LibraryScene, (String, SkipReason)> {
    let short = || digest[..12].to_owned();
    let receipt = verify_installed(root, digest).map_err(|_| (short(), SkipReason::Corrupt))?;
    let label = format!(
        "{} {}",
        display_safe(&receipt.metadata.id),
        display_safe(&receipt.metadata.version)
    );
    let skip = |reason| (label.clone(), reason);
    let tree = packages.join(digest);
    let manifest_bytes = read_bounded(&tree.join(MANIFEST_PATH), MAX_MANIFEST_BYTES as u64)
        .ok_or_else(|| skip(SkipReason::Corrupt))?;
    // The bytes are the ones validated at import: the receipt re-verified every file above.
    let manifest: Manifest =
        serde_json::from_slice(&manifest_bytes).map_err(|_| skip(SkipReason::Corrupt))?;
    if manifest.id != receipt.metadata.id || manifest.version != receipt.metadata.version {
        return Err(skip(SkipReason::Corrupt));
    }
    if !super::shell_state::valid_scene_package(&manifest.id)
        || manifest.id.starts_with(BUILTIN_PREFIX)
    {
        return Err(skip(SkipReason::ReservedId));
    }
    let Source::Scene { path } = &manifest.source else {
        return Err(skip(SkipReason::NotAScene));
    };
    let scene_bytes = read_bounded(&tree.join(path), MAX_SCENE_BYTES as u64)
        .ok_or_else(|| skip(SkipReason::Corrupt))?;
    let scene = validate_scene(&scene_bytes).map_err(|_| skip(SkipReason::InvalidScene))?;
    let facts = PackageFacts::from_manifest(&manifest, Some(&scene), digest);
    let report = evaluate_compatibility(&facts, profile, Trust::Unverified);
    if report.stored != StoredValidity::Valid || report.activation != Activation::Live {
        return Err(skip(SkipReason::Incompatible(report.reason_codes())));
    }
    let node = activate_from_scene(&scene, &scene.output).map_err(|error| {
        let kind = match error {
            ascii_scene::ActivationError::NotProcedural(kind) => kind.to_owned(),
            other => other.to_string(),
        };
        skip(SkipReason::NotActivatable(kind))
    })?;
    Ok(LibraryScene {
        package_id: manifest.id.clone(),
        version: manifest.version.clone(),
        name: bounded_name(&manifest.name),
        archive_sha256: digest.to_owned(),
        node,
    })
}

/// Scans the managed library at `library` for applicable scene packages.
pub(crate) fn scan(library: &Path, profile: &HostProfile) -> LibraryScan {
    let mut scan = LibraryScan::default();
    let packages: PathBuf = library.join("packages");
    let Ok(entries) = fs::read_dir(&packages) else {
        return scan;
    };
    let Ok(root) = LibraryRoot::open(library) else {
        return scan;
    };
    let mut digests: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_digest(name))
        .collect();
    digests.sort();
    digests.truncate(MAX_SCANNED_PACKAGES);
    let mut best: BTreeMap<String, LibraryScene> = BTreeMap::new();
    for digest in digests {
        match inspect(&root, &packages, &digest, profile) {
            Ok(scene) => {
                let newer = |a: &str, b: &str| match (SemVer::parse(a), SemVer::parse(b)) {
                    (Ok(a), Ok(b)) => a.precedence(&b) == std::cmp::Ordering::Greater,
                    _ => false,
                };
                match best.get(&scene.package_id) {
                    Some(current) if !newer(&scene.version, &current.version) => {
                        scan.skipped.push((
                            format!("{} {}", scene.package_id, scene.version),
                            SkipReason::OlderVersion,
                        ));
                    }
                    _ => {
                        if let Some(replaced) = best.insert(scene.package_id.clone(), scene) {
                            scan.skipped.push((
                                format!("{} {}", replaced.package_id, replaced.version),
                                SkipReason::OlderVersion,
                            ));
                        }
                    }
                }
            }
            Err(skipped) => scan.skipped.push(skipped),
        }
    }
    scan.scenes = best.into_values().collect();
    scan
}

#[cfg(test)]
pub(crate) mod library_scene_tests {
    use super::*;
    use crate::package_open::package_open_tests::{scratch, sha, zip};
    use ascii_scene::{EventHorizonV2Config, ProceduralNodeConfig};

    /// The Event Horizon low-power preset as published in Astraive/asciiwall-library.
    pub(crate) const LOW_POWER_SCENE: &str = r#"{"scene_version":"1.2","seed":4128,"nodes":[{"id":"hole","kind":"event-horizon-v2","params":{"speed":2,"inclination":6,"roll":-4,"spin":"counterclockwise","horizon":0.2,"disk_inner":6,"disk_outer":20,"temperature":5200,"beaming":0.8,"exposure":1,"stars":0.25,"twinkle":0,"quality":"low"}}],"edges":[],"output":"hole","controls":[]}"#;

    /// A scene package archive shaped like the library's Event Horizon recipe.
    pub(crate) fn scene_package(
        id: &str,
        version: &str,
        features: &[&str],
        scene: &str,
    ) -> Vec<u8> {
        let license = b"Original test fixture, CC0-1.0.\n";
        let manifest = serde_json::json!({
            "format": "asciiwall", "format_version": "1.0", "id": id,
            "version": version, "name": "Event Horizon", "summary": "Ray-traced black hole",
            "authors": [{"name": "AsciiWall contributors"}], "license": "CC0-1.0",
            "license_files": ["licenses/cc0-1.0.txt"],
            "engine": {"min_version": "0.1.0", "features_required": features},
            "source": {"kind": "scene", "path": "scene.json"},
            "settings": {"grid.columns": 200, "playback.fps": 30},
            "capabilities": {"required": [], "optional": []}, "tags": ["procedural"],
            "assets": [
                {"path": "scene.json", "media_type": "application/json",
                 "sha256": sha(scene.as_bytes()), "size": scene.len(), "license": "CC0-1.0"},
                {"path": "licenses/cc0-1.0.txt", "media_type": "text/plain",
                 "sha256": sha(license), "size": license.len(), "license": "CC0-1.0"},
            ],
        });
        zip(&[
            ("manifest.json", &serde_json::to_vec(&manifest).unwrap()),
            ("scene.json", scene.as_bytes()),
            ("licenses/cc0-1.0.txt", license),
        ])
    }

    pub(crate) fn install(library: &Path, archive: &[u8]) {
        let path = library.with_extension(format!("{}.asciiwall", sha(archive)));
        fs::write(&path, archive).unwrap();
        crate::package_open::import(&path, library).unwrap();
        let _ = fs::remove_file(path);
    }

    #[test]
    fn the_library_event_horizon_imports_as_live_and_activates() {
        let dir = scratch("library-eh");
        let library = dir.join("library");
        let archive = scene_package(
            "org.asciiwall.library.event-horizon",
            "2.0.0",
            &["scene-v1", "scene-event-horizon-v2"],
            LOW_POWER_SCENE,
        );
        let path = dir.join("event-horizon.asciiwall");
        fs::write(&path, &archive).unwrap();
        // The association handler's import now evaluates compatibility against this host.
        let outcome = crate::package_open::import(&path, &library).unwrap();
        let compatibility = &outcome.receipt.metadata.compatibility;
        assert!(compatibility.evaluated);
        assert_eq!(
            (
                compatibility.stored.as_str(),
                compatibility.activation.as_str()
            ),
            ("valid", "live"),
            "{:?}",
            compatibility.reasons
        );
        let scan = scan(&library, &desktop_host_profile());
        assert!(scan.skipped.is_empty(), "{:?}", scan.skipped);
        let scene = scan.find("org.asciiwall.library.event-horizon").unwrap();
        assert_eq!(
            (scene.version.as_str(), scene.name.as_str()),
            ("2.0.0", "Event Horizon")
        );
        assert_eq!(
            scene.node.config,
            ProceduralNodeConfig::EventHorizonV2(EventHorizonV2Config::low_power())
        );
        assert_eq!(
            (scene.node.node_id.as_str(), scene.node.seed),
            ("hole", 4128)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn incompatible_reserved_corrupt_and_older_packages_are_not_offered() {
        let dir = scratch("library-skip");
        let library = dir.join("library");
        // Unknown feature: blocked by the compatibility query.
        install(
            &library,
            &scene_package(
                "example.future",
                "1.0.0",
                &["scene-v1", "scene-event-horizon-v2", "future-feature-x"],
                LOW_POWER_SCENE,
            ),
        );
        // A built-in id may not be shadowed by a library package.
        install(
            &library,
            &scene_package(
                "scene.particles",
                "9.0.0",
                &["scene-v1", "scene-event-horizon-v2"],
                LOW_POWER_SCENE,
            ),
        );
        // A valid scene whose output has no generator activation path.
        let solid = r##"{"scene_version":"1.0","seed":1,"nodes":[{"id":"s","kind":"solid","params":{"color":"#000000ff"}}],"edges":[],"output":"s","controls":[]}"##;
        install(
            &library,
            &scene_package("example.solid", "1.0.0", &["scene-v1"], solid),
        );
        // Two versions of one package: only the newest is offered.
        for version in ["1.0.0", "1.1.0"] {
            install(
                &library,
                &scene_package(
                    "example.hole",
                    version,
                    &["scene-v1", "scene-event-horizon-v2"],
                    LOW_POWER_SCENE,
                ),
            );
        }
        let scan = scan(&library, &desktop_host_profile());
        let offered: Vec<(&str, &str)> = scan
            .scenes
            .iter()
            .map(|scene| (scene.package_id.as_str(), scene.version.as_str()))
            .collect();
        assert_eq!(offered, [("example.hole", "1.1.0")]);
        let reason = |label: &str| {
            scan.skipped
                .iter()
                .find(|(skipped, _)| skipped == label)
                .map(|(_, reason)| reason.clone())
        };
        assert_eq!(
            reason("example.future 1.0.0"),
            Some(SkipReason::Incompatible(vec!["feature-unknown"]))
        );
        assert_eq!(
            reason("scene.particles 9.0.0"),
            Some(SkipReason::ReservedId)
        );
        assert_eq!(
            reason("example.solid 1.0.0"),
            Some(SkipReason::NotActivatable("solid".to_owned()))
        );
        assert_eq!(reason("example.hole 1.0.0"), Some(SkipReason::OlderVersion));

        // Editing an installed file makes the whole tree untrusted.
        let tree = fs::read_dir(library.join("packages"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|tree| {
                fs::read_to_string(tree.join(ascii_package::RECEIPT_FILE))
                    .is_ok_and(|receipt| receipt.contains("\"1.1.0\""))
            })
            .unwrap();
        fs::write(
            tree.join("scene.json"),
            LOW_POWER_SCENE.replace("4128", "4129"),
        )
        .unwrap();
        let scan = super::scan(&library, &desktop_host_profile());
        assert_eq!(
            scan.find("example.hole")
                .map(|scene| scene.version.as_str()),
            Some("1.0.0"),
            "the verified older version is offered instead"
        );
        assert!(
            scan.skipped
                .iter()
                .any(|(_, reason)| *reason == SkipReason::Corrupt)
        );
        let _ = fs::remove_dir_all(dir);
    }
}
